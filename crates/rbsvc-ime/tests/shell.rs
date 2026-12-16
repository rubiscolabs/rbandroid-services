//! The shell side: `com.rubisco.ImeShellBridge` driven through its binder protocol by a Rust "shell"
//! (a `ShellCallbackStub` over a recording keyboard), against a fake app.

mod common;

use std::sync::{Arc, Mutex};

use common::*;
use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{Parcel, SpIBinder, Status};
use rbifaces::r#gen::com::android::internal::view::i_input_method_manager::{IInputMethodManager, InputMethodManagerProxy};
use rbime::*;
use rbsvc_ime::future::FutureValue;
use rbsvc_ime::shell_bridge::*;
use rbsvc_ime::*;

/// A shell that records the messages it receives (the Dart side's job, done in Rust).
#[derive(Default)]
struct Kb {
    msgs: Mutex<Vec<ShellMsg>>,
}

impl ShellKeyboard for Kb {
    fn on_ime_effect(&self, e: &ImeEffect) {
        self.msgs.lock().unwrap().push(ShellMsg::Ime(e.clone()));
    }
    fn input_connection_result(&self, request: RequestId, result: &IcResult) {
        self.msgs.lock().unwrap().push(ShellMsg::InputResult { request, result: result.clone() });
    }
    fn ime_window_status(&self, display: DisplayId, vis: i32, back_disposition: i32, show_switcher: bool) {
        self.msgs.lock().unwrap().push(ShellMsg::WindowStatus { display, vis, back_disposition, show_switcher });
    }
}

impl Kb {
    fn take(&self) -> Vec<ShellMsg> {
        std::mem::take(&mut *self.msgs.lock().unwrap())
    }
    fn find<T>(&self, f: impl Fn(&ShellMsg) -> Option<T>) -> Option<T> {
        self.msgs.lock().unwrap().iter().find_map(f)
    }
}

struct Shell {
    bridge: SpIBinder,
    kb: Arc<Kb>,
    cb: SpIBinder,
}

impl Shell {
    fn call(&self, code: u32, args: impl FnOnce(&mut Parcel)) -> Parcel {
        let mut d = Parcel::new();
        d.write_interface_token(DESCRIPTOR);
        args(&mut d);
        let mut r = self.bridge.transact(code, &d, 0).unwrap();
        Status::read_header(&mut r).unwrap();
        r
    }
    fn int(&self, code: u32, args: impl FnOnce(&mut Parcel)) -> i32 {
        self.call(code, args).read_i32().unwrap()
    }
    fn boolean(&self, code: u32, args: impl FnOnce(&mut Parcel)) -> bool {
        self.call(code, args).read_bool().unwrap()
    }
}

fn setup() -> (World, Shell, App, SpIBinder) {
    let sched = ManualScheduler::new();
    let wm = Arc::new(FakeWm::default());
    let tokens = Arc::new(DefaultWindowTokens::new());
    let mut hooks = Hooks::new(sched.clone());
    hooks.perms = Arc::new(AllowAll);
    hooks.tokens = tokens.clone();
    hooks.wm = Some(wm.clone());
    let svc = ImeSvc::new(ImeConfig::default(), hooks);
    svc.system_ready();
    let fake = FakeShell::new(false);
    let wd = World { svc: svc.clone(), sched, shell: fake, wm, tokens };
    let kb = Arc::new(Kb::default());
    let cb = ShellCallbackStub::new(kb.clone());
    let bridge = ShellBridge::new(svc.clone());
    let shell = Shell { bridge, kb, cb };
    shell.call(tx::CONNECT, |d| d.write_strong_binder(Some(&shell.cb)));
    let mgr = svc.binder();
    let app = App::new(10001, 4242);
    InputMethodManagerProxy::new(mgr.clone()).add_client(&app.client, &app.editor, 0).unwrap();
    (wd, shell, app, mgr)
}

fn bind_token(sh: &Shell) -> ImeToken {
    sh.kb.find(|m| if let ShellMsg::Ime(ImeEffect::Bind { token, .. }) = m { Some(*token) } else { None }).expect("Bind reached the shell")
}

fn input_token(sh: &Shell) -> InputToken {
    sh.kb.find(|m| if let ShellMsg::Ime(ImeEffect::StartInput { input_token, .. }) = m { Some(*input_token) } else { None }).expect("StartInput reached the shell")
}

#[test]
fn the_shell_connects_is_bound_and_types_through_the_bridge() {
    let (wd, sh, app, mgr) = setup();
    start_input(&mgr, &app, &StartArgs::text_field("com.example")).unwrap();
    // cold start: only Bind has arrived; the keyboard process answers
    let msgs = sh.kb.take();
    assert!(matches!(&msgs[..], [ShellMsg::Ime(ImeEffect::Bind { method_id, .. })] if method_id == "com.rubisco.keyboard/.Ime"), "{msgs:?}");
    let token = match &msgs[0] {
        ShellMsg::Ime(ImeEffect::Bind { token, .. }) => *token,
        _ => unreachable!(),
    };
    // a stale token is refused with a status, not an exception
    assert!(!sh.boolean(tx::IME_CONNECTED, |d| d.write_i64(9999)));
    assert!(sh.boolean(tx::IME_CONNECTED, |d| d.write_i64(token.0 as i64)));
    let names: Vec<_> = sh
        .kb
        .take()
        .iter()
        .map(|m| match m {
            ShellMsg::Ime(ImeEffect::Initialize { .. }) => "initialize",
            ShellMsg::Ime(ImeEffect::BindInput { .. }) => "bind_input",
            ShellMsg::Ime(ImeEffect::SetSessionEnabled { .. }) => "session",
            ShellMsg::Ime(ImeEffect::StartInput { .. }) => "start_input",
            _ => "other",
        })
        .collect();
    assert_eq!(names, ["initialize", "bind_input", "session", "start_input"]);
    let _ = wd;
}

#[test]
fn show_hide_and_the_ime_inset_through_the_bridge() {
    let (wd, sh, app, mgr) = setup();
    start_input(&mgr, &app, &StartArgs::text_field("com.example")).unwrap();
    let token = bind_token(&sh);
    sh.boolean(tx::IME_CONNECTED, |d| d.write_i64(token.0 as i64));
    sh.kb.take();
    let win = w(&wd.tokens, &app.window);
    wd.svc.ime_requested_changed(Some(win), true, None);
    assert!(sh.kb.take().iter().any(|m| matches!(m, ShellMsg::Ime(ImeEffect::Show { .. }))));
    // the keyboard animated in: it reports its height
    assert_eq!(sh.int(tx::IME_WINDOW_VISIBLE, |d| { d.write_i64(token.0 as i64); d.write_i32(650); }), status::OK);
    assert!(wd.wm.take().contains(&WmEvent::Insets { display: 0, height: 650, visible: true }));
    // a stale token: INVALID_IME_TOKEN
    assert_eq!(sh.int(tx::IME_WINDOW_VISIBLE, |d| { d.write_i64(7777); d.write_i32(1); }), status::INVALID_IME_TOKEN);
    wd.svc.ime_requested_changed(Some(win), false, None);
    assert!(sh.kb.take().iter().any(|m| matches!(m, ShellMsg::Ime(ImeEffect::Hide { .. }))));
    assert_eq!(sh.int(tx::IME_WINDOW_HIDDEN, |d| d.write_i64(token.0 as i64)), status::OK);
    assert!(wd.wm.take().iter().any(|e| matches!(e, WmEvent::Insets { visible: false, .. })));
}

#[test]
fn editor_operations_reach_the_app_and_answers_come_back_under_the_shells_tag() {
    let (wd, sh, app, mgr) = setup();
    start_input(&mgr, &app, &StartArgs::text_field("com.example")).unwrap();
    let token = bind_token(&sh);
    sh.boolean(tx::IME_CONNECTED, |d| d.write_i64(token.0 as i64));
    let input = input_token(&sh);
    let i = input.0 as i64;
    app.editor_log.take();
    assert_eq!(sh.int(tx::COMMIT_TEXT, |d| { d.write_i64(i); d.write_str16("héllo"); d.write_i32(1); }), status::OK);
    assert_eq!(sh.int(tx::SET_COMPOSING_TEXT, |d| { d.write_i64(i); d.write_str16("wo"); d.write_i32(1); }), status::OK);
    assert_eq!(sh.int(tx::FINISH_COMPOSING_TEXT, |d| d.write_i64(i)), status::OK);
    assert_eq!(sh.int(tx::DELETE_SURROUNDING_TEXT, |d| { d.write_i64(i); d.write_i32(2); d.write_i32(0); }), status::OK);
    assert_eq!(sh.int(tx::DELETE_SURROUNDING_TEXT_IN_CODE_POINTS, |d| { d.write_i64(i); d.write_i32(1); d.write_i32(1); }), status::OK);
    assert_eq!(sh.int(tx::SEND_KEY_EVENT, |d| { d.write_i64(i); d.write_i32(0); d.write_i32(67); d.write_i32(0); }), status::OK);
    assert_eq!(sh.int(tx::PERFORM_EDITOR_ACTION, |d| { d.write_i64(i); d.write_i32(3); }), status::OK);
    assert_eq!(sh.int(tx::SET_SELECTION, |d| { d.write_i64(i); d.write_i32(1); d.write_i32(2); }), status::OK);
    assert_eq!(sh.int(tx::SET_COMPOSING_REGION, |d| { d.write_i64(i); d.write_i32(0); d.write_i32(2); }), status::OK);
    assert_eq!(sh.int(tx::BEGIN_BATCH_EDIT, |d| d.write_i64(i)), status::OK);
    assert_eq!(sh.int(tx::END_BATCH_EDIT, |d| d.write_i64(i)), status::OK);
    assert_eq!(sh.int(tx::SET_IME_CONSUMES_INPUT, |d| { d.write_i64(i); d.write_bool(true); }), status::OK);
    let got: Vec<IcCall> = app.editor_log.take().into_iter().map(|(_, c)| c).collect();
    assert_eq!(got[0], IcCall::CommitText { text: "héllo".into(), new_cursor_position: 1, attribute: None });
    assert_eq!(got[1], IcCall::SetComposingText { text: "wo".into(), new_cursor_position: 1, attribute: None });
    assert_eq!(got[2], IcCall::FinishComposingText);
    assert_eq!(got[3], IcCall::DeleteSurroundingText { before_length: 2, after_length: 0 });
    assert_eq!(got[4], IcCall::DeleteSurroundingTextInCodePoints { before_length: 1, after_length: 1 });
    assert!(matches!(&got[5], IcCall::SendKeyEvent { event } if event.key_code == 67 && event.flags & KeyEvent::FLAG_SOFT_KEYBOARD != 0));
    assert_eq!(got[6], IcCall::PerformEditorAction { action_code: 3 });
    assert_eq!(got[7], IcCall::SetSelection { start: 1, end: 2 });
    assert_eq!(got[8], IcCall::SetComposingRegion { start: 0, end: 2, attribute: None });
    assert_eq!(got[9], IcCall::BeginBatchEdit);
    assert_eq!(got[10], IcCall::EndBatchEdit);
    assert_eq!(got[11], IcCall::SetImeConsumesInput { ime_consumes_input: true });

    // requests: the answer is delivered under the shell's own tag, even when it arrives before the call returns
    app.editor_log.respond_with(|c| {
        Some(Ok(match c {
            IcCall::GetTextBeforeCursor { .. } => FutureValue::Text("abc".into()),
            IcCall::GetTextAfterCursor { .. } => FutureValue::Text("def".into()),
            IcCall::GetSelectedText { .. } => FutureValue::Null,
            IcCall::GetSurroundingText { .. } => FutureValue::SurroundingText(rbime::SurroundingText { text: "abcdef".into(), selection_start: 3, selection_end: 3, offset: 0 }),
            IcCall::GetCursorCapsMode { .. } => FutureValue::Int(4096),
            IcCall::RequestCursorUpdates { .. } => FutureValue::Bool(true),
            _ => return None,
        }))
    });
    sh.kb.take();
    assert_eq!(sh.int(tx::GET_TEXT_BEFORE_CURSOR, |d| { d.write_i64(i); d.write_i32(3); d.write_i32(0); d.write_i64(1001); }), status::OK);
    assert_eq!(sh.int(tx::GET_TEXT_AFTER_CURSOR, |d| { d.write_i64(i); d.write_i32(3); d.write_i32(0); d.write_i64(1002); }), status::OK);
    assert_eq!(sh.int(tx::GET_SELECTED_TEXT, |d| { d.write_i64(i); d.write_i32(0); d.write_i64(1003); }), status::OK);
    assert_eq!(sh.int(tx::GET_SURROUNDING_TEXT, |d| { d.write_i64(i); d.write_i32(3); d.write_i32(3); d.write_i32(0); d.write_i64(1004); }), status::OK);
    assert_eq!(sh.int(tx::GET_CURSOR_CAPS_MODE, |d| { d.write_i64(i); d.write_i32(0x7000); d.write_i64(1005); }), status::OK);
    assert_eq!(sh.int(tx::REQUEST_CURSOR_UPDATES, |d| { d.write_i64(i); d.write_i32(3); d.write_i32(-1); d.write_i64(1006); }), status::OK);
    let results: Vec<(u64, IcResult)> = sh
        .kb
        .take()
        .into_iter()
        .filter_map(|m| if let ShellMsg::InputResult { request, result } = m { Some((request.0, result)) } else { None })
        .collect();
    assert_eq!(
        results,
        vec![
            (1001, Ok(IcReply::Text(Some("abc".into())))),
            (1002, Ok(IcReply::Text(Some("def".into())))),
            (1003, Ok(IcReply::Text(None))),
            (1004, Ok(IcReply::SurroundingText(Some(rbime::SurroundingText { text: "abcdef".into(), selection_start: 3, selection_end: 3, offset: 0 })))),
            (1005, Ok(IcReply::Int(4096))),
            (1006, Ok(IcReply::Bool(true))),
        ]
    );
    // a timed out request is also reported under its tag
    app.editor_log.respond_with(|_| None);
    sh.int(tx::GET_TEXT_BEFORE_CURSOR, |d| { d.write_i64(i); d.write_i32(1); d.write_i32(0); d.write_i64(2000); });
    assert!(sh.kb.take().is_empty());
    wd.sched.advance(2200);
    let t = sh.kb.take();
    assert!(matches!(&t[..], [ShellMsg::InputResult { request, result: Err(IcFailure::TimedOut) }] if request.0 == 2000), "{t:?}");
    // a stale input: STALE_INPUT status
    assert_eq!(sh.int(tx::COMMIT_TEXT, |d| { d.write_i64(i + 1000); d.write_str16("x"); d.write_i32(1); }), status::STALE_INPUT);
}

#[test]
fn switching_and_window_status_calls_have_answers() {
    let (_wd, sh, app, mgr) = setup();
    start_input(&mgr, &app, &StartArgs::text_field("com.example")).unwrap();
    let token = bind_token(&sh);
    let t = token.0 as i64;
    sh.boolean(tx::IME_CONNECTED, |d| d.write_i64(t));
    let input = input_token(&sh);
    assert_eq!(sh.int(tx::IME_SET_WINDOW_STATUS, |d| { d.write_i64(t); d.write_i32(3); d.write_i32(0); }), status::OK);
    assert!(sh.kb.take().iter().any(|m| matches!(m, ShellMsg::WindowStatus { vis: 3, .. })));
    assert_eq!(sh.int(tx::IME_REPORT_FULLSCREEN_MODE, |d| { d.write_i64(t); d.write_bool(true); }), status::OK);
    assert!(app.client_log.all().iter().any(|e| matches!(e, ClientEvent::ReportFullscreenMode(true))));
    assert_eq!(sh.int(tx::IME_REPORT_START_INPUT, |d| { d.write_i64(t); d.write_i64(input.0 as i64); }), status::OK);
    assert_eq!(sh.int(tx::IME_NOTIFY_USER_ACTION, |d| d.write_i64(t)), status::OK);
    // one IME, one subtype: nothing to switch to
    assert!(!sh.boolean(tx::IME_SWITCH_TO_NEXT, |d| { d.write_i64(t); d.write_bool(false); }));
    assert!(!sh.boolean(tx::IME_SWITCH_TO_PREVIOUS, |d| d.write_i64(t)));
    assert!(!sh.boolean(tx::IME_SHOULD_OFFER_SWITCHING, |d| d.write_i64(t)));
    // an unknown IME: REFUSED
    assert_eq!(sh.int(tx::IME_SET_INPUT_METHOD, |d| { d.write_i64(t); d.write_str16("no/.Such"); d.write_i32(0); }), status::REFUSED);
    // showMySoftInput / hideMySoftInput are accepted for the current token
    assert_eq!(sh.int(tx::IME_SHOW_MY_SOFT_INPUT, |d| d.write_i64(t)), status::OK);
    assert_eq!(sh.int(tx::IME_HIDE_MY_SOFT_INPUT, |d| d.write_i64(t)), status::OK);
    assert_eq!(sh.int(tx::IME_SWITCH_BUTTON_CLICK, |d| { d.write_i64(t); d.write_i32(0); }), status::OK);
}

#[test]
fn a_dead_shell_is_dropped_and_a_new_one_replaces_the_old() {
    let (wd, sh, app, mgr) = setup();
    start_input(&mgr, &app, &StartArgs::text_field("com.example")).unwrap();
    assert!(sh.kb.take().iter().any(|m| matches!(m, ShellMsg::Ime(ImeEffect::Bind { .. }))));
    // a second shell connects: the first receives nothing more
    let kb2 = Arc::new(Kb::default());
    let cb2 = ShellCallbackStub::new(kb2.clone());
    sh.call(tx::CONNECT, |d| d.write_strong_binder(Some(&cb2)));
    wd.svc.hide_input_method(ShowHideReason::HideByPolicy, 0);
    wd.svc.set_interactive(false);
    wd.svc.set_interactive(true);
    assert!(sh.kb.take().is_empty());
    // disconnect: the service forgets the shell (effects are dropped, nothing panics)
    sh.call(tx::DISCONNECT, |_| {});
    wd.svc.hide_input_method(ShowHideReason::HideByPolicy, 0);
    // calls from a non-shell are refused by the permission
    let strict = {
        let sched = ManualScheduler::new();
        let mut hooks = Hooks::new(sched);
        hooks.perms = Arc::new(rbsvc_ime::SystemOnly);
        let svc = ImeSvc::new(ImeConfig::default(), hooks);
        ShellBridge::new(svc)
    };
    let mut d = Parcel::new();
    d.write_interface_token(DESCRIPTOR);
    d.write_i64(1);
    let mut r = rbbinder::with_calling_identity(1, 10001, || strict.transact(tx::IME_CONNECTED, &d, 0)).unwrap();
    assert!(matches!(Status::read_header(&mut r), Err(Status::Exception { code: EX_SECURITY, .. })));
    // wrong interface token
    let mut d = Parcel::new();
    d.write_interface_token("other");
    let mut r = sh.bridge.transact(tx::IME_CONNECTED, &d, 0).unwrap();
    assert!(matches!(Status::read_header(&mut r), Err(Status::Exception { code: EX_SECURITY, .. })));
}

#[test]
fn the_ime_back_callback_can_be_answered_through_the_bridge() {
    let (_wd, sh, app, mgr) = setup();
    start_input(&mgr, &app, &StartArgs::text_field("com.example")).unwrap();
    let token = bind_token(&sh);
    sh.boolean(tx::IME_CONNECTED, |d| d.write_i64(token.0 as i64));
    let back = sh
        .kb
        .find(|m| if let ShellMsg::Ime(ImeEffect::StartInput { ime_back_callback, .. }) = m { *ime_back_callback } else { None })
        .expect("the app's imeBackCallbackReceiver id");
    assert_eq!(sh.int(tx::IME_SEND_BACK_RESULT, |d| { d.write_i64(back as i64); d.write_i32(1); }), status::OK);
    assert_eq!(sh.int(tx::IME_SEND_BACK_RESULT, |d| { d.write_i64(12345); d.write_i32(1); }), status::REFUSED);
}
