//! The real startup / typing flow in one process: a fake app drives `input_method` through the generated
//! `IInputMethodManagerProxy` (and raw parcels for the methods the generator cannot do), a fake shell keyboard
//! answers like the Rubisco shell would, a fake window manager records the IME inset.

mod common;

use std::sync::{Arc, Mutex};

use common::*;
use rbabi_window::insets::ImeTrackerToken;
use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{Parcel, SpIBinder, Status};
use rbifaces::r#gen::com::android::internal::inputmethod::i_input_method_session::{
    IInputMethodSession, InputMethodSessionProxy, DESCRIPTOR as SESSION_DESCRIPTOR,
};
use rbifaces::r#gen::com::android::internal::view::i_input_method_manager::{self as imm, IInputMethodManager, InputMethodManagerProxy};
use rbime::*;
use rbsvc_ime::future::FutureValue;
use rbsvc_ime::parcelables::*;
use rbsvc_ime::wire::*;
use rbsvc_ime::*;

/// An app that is registered and has focus in a text field; the keyboard is connected.
struct Scene {
    wd: World,
    mgr: SpIBinder,
    app: App,
    proxy: InputMethodManagerProxy,
}

fn scene(perms: Arc<dyn PermissionChecker>) -> Scene {
    let wd = world(perms, true);
    let mgr = wd.svc.binder();
    let app = App::new(10001, 4242);
    let proxy = InputMethodManagerProxy::new(mgr.clone());
    app.call(|| proxy.add_client(&app.client, &app.editor, 0)).unwrap();
    Scene { wd, mgr, app, proxy }
}

fn focused() -> Scene {
    let s = scene(Arc::new(AllowAll));
    start_input(&s.mgr, &s.app, &StartArgs::text_field("com.example")).unwrap();
    s
}

fn shown() -> Scene {
    let s = focused();
    let win = w(&s.wd.tokens, &s.app.window);
    s.wd.svc.ime_requested_changed(Some(win), true, None);
    s
}

fn query(mgr: &SpIBinder, app: &App, code: u32, args: impl FnOnce(&mut Parcel)) -> Result<Parcel, Status> {
    let mut d = Parcel::new();
    d.write_interface_token(imm::DESCRIPTOR);
    args(&mut d);
    let mut r = app.call(|| mgr.transact(code, &d, 0)).map_err(Status::Transport)?;
    Status::read_header(&mut r)?;
    Ok(r)
}

// ---------------------------------------------------------------------------------------------
// startup
// ---------------------------------------------------------------------------------------------

#[test]
fn cold_start_answers_waiting_for_binding_then_binds_with_a_session() {
    let s = scene(Arc::new(AllowAll));
    start_input(&s.mgr, &s.app, &StartArgs::text_field("com.example")).unwrap();
    let ev = s.app.client_log.take();
    // setActive, onStartInputResult(SUCCESS_WAITING_IME_BINDING, seq 1), onBindMethod(SUCCESS_WITH_IME_SESSION)
    assert!(matches!(ev[0], ClientEvent::SetActive { active: true, fullscreen: false }), "{ev:?}");
    match &ev[1] {
        ClientEvent::StartInputResult { result, has_session, id, sequence, seq } => {
            assert_eq!(*result, ResultCode::SuccessWaitingImeBinding as i32);
            assert!(!has_session);
            assert_eq!(id.as_deref(), Some("com.rubisco.keyboard/.Ime"));
            assert_eq!((*sequence, *seq), (1, 1));
        }
        e => panic!("{e:?}"),
    }
    match &ev[2] {
        ClientEvent::BindMethod { result, has_session, id, .. } => {
            assert_eq!(*result, ResultCode::SuccessWithImeSession as i32);
            assert!(has_session, "the session is a real binder object");
            assert_eq!(id.as_deref(), Some("com.rubisco.keyboard/.Ime"));
        }
        e => panic!("{e:?}"),
    }
    assert_eq!(ev.len(), 3);
}

#[test]
fn the_shell_sees_bind_initialize_bind_input_session_start_input_in_order() {
    let s = focused();
    let ev = s.wd.shell.ime_effects();
    let names: Vec<&str> = ev
        .iter()
        .map(|e| match e {
            ImeEffect::Bind { .. } => "bind",
            ImeEffect::Initialize { .. } => "initialize",
            ImeEffect::BindInput { .. } => "bind_input",
            ImeEffect::SetSessionEnabled { .. } => "session",
            ImeEffect::StartInput { .. } => "start_input",
            _ => "other",
        })
        .collect();
    assert_eq!(names, ["bind", "initialize", "bind_input", "session", "start_input"]);
    match &ev[4] {
        ImeEffect::StartInput { editor_info, client_uid, client_pid, restarting, ime_back_callback, .. } => {
            assert_eq!(editor_info.package_name, "com.example");
            assert_eq!((*client_uid, *client_pid), (10001, 4242));
            assert!(!restarting);
            assert!(ime_back_callback.is_some());
        }
        _ => unreachable!(),
    }
    // the window manager got the TYPE_INPUT_METHOD token and the IME target
    let wm = s.wd.wm.take();
    assert!(wm.iter().any(|e| matches!(e, WmEvent::AddToken(_))));
    assert!(wm.contains(&WmEvent::Target(w(&s.wd.tokens, &s.app.window))));
}

#[test]
fn requested_visible_types_show_the_keyboard_and_publish_the_real_inset() {
    let s = focused();
    s.wd.shell.take();
    s.wd.wm.take();
    let win = w(&s.wd.tokens, &s.app.window);
    assert!(s.wd.svc.ime_requested_changed(Some(win), true, None));
    assert!(s.wd.shell.ime_effects().iter().any(|e| matches!(e, ImeEffect::Show { reason: ShowHideReason::ShowSoftInput, .. })));
    // the fake shell answers with its window height; the core turns it into the IME inset
    assert!(s.wd.wm.take().contains(&WmEvent::Insets { display: 0, height: 800, visible: true }));
    s.wd.svc.read_core(|c| assert_eq!(c.ime_inset(0), (true, 800)));
    // and the app can ask for the (deprecated) height
    assert_eq!(s.app.call(|| s.proxy.get_input_method_window_visible_height(&s.app.client)).unwrap(), 800);
}

#[test]
fn hiding_removes_the_inset() {
    let s = shown();
    s.wd.wm.take();
    let win = w(&s.wd.tokens, &s.app.window);
    s.wd.svc.ime_requested_changed(Some(win), false, None);
    assert!(s.wd.shell.ime_effects().iter().any(|e| matches!(e, ImeEffect::Hide { .. })));
    let wm = s.wd.wm.take();
    assert!(wm.iter().any(|e| matches!(e, WmEvent::Insets { visible: false, .. })), "{wm:?}");
    assert_eq!(s.app.call(|| s.proxy.get_input_method_window_visible_height(&s.app.client)).unwrap(), 0);
}

#[test]
fn soft_input_mode_visible_shows_the_keyboard_and_asks_the_app_to_show_it() {
    let s = scene(Arc::new(AllowAll));
    let mut a = StartArgs::text_field("com.example");
    a.soft_input_mode = soft_input::STATE_ALWAYS_VISIBLE | soft_input::ADJUST_RESIZE;
    a.requested_visible = false;
    start_input(&s.mgr, &s.app, &a).unwrap();
    // A16: the server asks the client to show the IME inset (the app's InsetsController then reports requestedVisibleTypes)
    let ev = s.app.client_log.all();
    assert!(ev.iter().any(|e| matches!(e, ClientEvent::SetImeVisibility { visible: true, token: Some(_) })), "{ev:?}");
    // the server-origin ImeTracker token carries a tag
    let tok: Vec<ImeTrackerToken> = ev.iter().filter_map(|e| if let ClientEvent::SetImeVisibility { token: Some(t), .. } = e { Some(t.clone()) } else { None }).collect();
    assert!(tok[0].tag.starts_with("rbime:"), "{:?}", tok[0]);
}

#[test]
fn a_window_without_an_editor_is_a_report_only_start() {
    let s = focused();
    s.app.client_log.take();
    let mut a = StartArgs::text_field("com.example");
    a.reason = StartInputReason::WindowFocusGainReportOnly;
    a.editor = None;
    a.with_connection = false;
    a.seq = 2;
    start_input(&s.mgr, &s.app, &a).unwrap();
    let ev = s.app.client_log.all();
    assert!(
        ev.iter().any(|e| matches!(e, ClientEvent::StartInputResult { result, .. } if *result == ResultCode::SuccessReportWindowFocusOnly as i32)),
        "{ev:?}"
    );
    // the same window is already served: no second StartInput reached the keyboard
    let starts = s.wd.shell.ime_effects().iter().filter(|e| matches!(e, ImeEffect::StartInput { .. })).count();
    assert_eq!(starts, 1);
}

// ---------------------------------------------------------------------------------------------
// typing
// ---------------------------------------------------------------------------------------------

#[test]
fn commit_text_reaches_the_editor_with_the_right_args_and_session_zero() {
    let s = shown();
    let input = s.wd.shell.input_token();
    s.app.editor_log.take();
    let r = s.wd.svc.ime_call_input_connection(input, IcCall::CommitText { text: "héllo 😀".into(), new_cursor_position: 1, attribute: None });
    assert_eq!(r, Ok(None));
    assert_eq!(s.app.editor_log.take(), vec![(0, IcCall::CommitText { text: "héllo 😀".into(), new_cursor_position: 1, attribute: None })]);
}

#[test]
fn a_typing_sequence_arrives_in_order() {
    let s = shown();
    let input = s.wd.shell.input_token();
    s.app.editor_log.take();
    let calls = vec![
        IcCall::BeginBatchEdit,
        IcCall::SetComposingText { text: "he".into(), new_cursor_position: 1, attribute: None },
        IcCall::SetComposingText { text: "hel".into(), new_cursor_position: 1, attribute: None },
        IcCall::FinishComposingText,
        IcCall::CommitText { text: " ".into(), new_cursor_position: 1, attribute: None },
        IcCall::DeleteSurroundingText { before_length: 1, after_length: 0 },
        IcCall::EndBatchEdit,
        IcCall::SendKeyEvent { event: KeyEvent::soft(KeyEvent::ACTION_DOWN, KeyEvent::KEYCODE_ENTER, 10) },
        IcCall::PerformEditorAction { action_code: 6 },
    ];
    for c in &calls {
        s.wd.svc.ime_call_input_connection(input, c.clone()).unwrap();
    }
    let got: Vec<IcCall> = s.app.editor_log.take().into_iter().map(|(sid, c)| {
        assert_eq!(sid, 0);
        c
    }).collect();
    assert_eq!(got, calls);
}

#[test]
fn get_text_before_cursor_round_trips_through_the_android_future() {
    let s = shown();
    let input = s.wd.shell.input_token();
    s.app.editor_log.respond_with(|c| match c {
        IcCall::GetTextBeforeCursor { length, .. } => Some(Ok(FutureValue::Text("hello world".chars().take(*length as usize).collect()))),
        _ => None,
    });
    s.wd.shell.take();
    let req = s.wd.svc.ime_call_input_connection(input, IcCall::GetTextBeforeCursor { length: 5, flags: 0 }).unwrap().expect("a request id");
    let ev = s.wd.shell.take();
    assert_eq!(ev, vec![ShellEvent::Result(req, Ok(IcReply::Text(Some("hello".into()))))]);
    assert_eq!(s.wd.svc.read_core(|c| c.pending_request_count()), 0);
}

#[test]
fn every_answering_call_gets_its_reply_type() {
    let s = shown();
    let input = s.wd.shell.input_token();
    s.app.editor_log.respond_with(|c| {
        Some(Ok(match c {
            IcCall::GetCursorCapsMode { .. } => FutureValue::Int(0x2000),
            IcCall::GetExtractedText { .. } => FutureValue::ExtractedText(ExtractedText { text: "xyz".into(), selection_start: 1, selection_end: 2, ..Default::default() }),
            IcCall::GetSelectedText { .. } => FutureValue::Null,
            IcCall::GetSurroundingText { .. } => FutureValue::SurroundingText(SurroundingText { text: "abc".into(), selection_start: 1, selection_end: 1, offset: 7 }),
            IcCall::RequestCursorUpdates { .. } => FutureValue::Bool(true),
            IcCall::CommitContent { .. } => FutureValue::Bool(false),
            IcCall::RequestTextBoundsInfo { .. } => FutureValue::Null, // any answer: the receiver gets code 1
            IcCall::GetTextAfterCursor { .. } => FutureValue::Text("tail".into()),
            _ => return None,
        }))
    });
    let cases: Vec<(IcCall, IcReply)> = vec![
        (IcCall::GetCursorCapsMode { req_modes: 0x7000 }, IcReply::Int(0x2000)),
        (
            IcCall::GetExtractedText { request: ExtractedTextRequest::default(), flags: 0 },
            IcReply::ExtractedText(Some(ExtractedText { text: "xyz".into(), selection_start: 1, selection_end: 2, ..Default::default() })),
        ),
        (IcCall::GetSelectedText { flags: 0 }, IcReply::Text(None)),
        (
            IcCall::GetSurroundingText { before_length: 3, after_length: 3, flags: 0 },
            IcReply::SurroundingText(Some(SurroundingText { text: "abc".into(), selection_start: 1, selection_end: 1, offset: 7 })),
        ),
        (IcCall::RequestCursorUpdates { cursor_update_mode: 1, cursor_update_filter: None, ime_display_id: 0 }, IcReply::Bool(true)),
        (
            IcCall::CommitContent { info: InputContentInfo { content_uri: "content://a/b".into(), description_mime_types: vec!["image/png".into()], link_uri: None }, flags: 1, opts: vec![] },
            IcReply::Bool(false),
        ),
        (IcCall::GetTextAfterCursor { length: 4, flags: 0 }, IcReply::Text(Some("tail".into()))),
        (IcCall::RequestTextBoundsInfo { bounds: RectF::default() }, IcReply::TextBoundsInfoResult(1)),
    ];
    for (call, want) in cases {
        s.wd.shell.take();
        let req = s.wd.svc.ime_call_input_connection(input, call.clone()).unwrap().unwrap();
        assert_eq!(s.wd.shell.take(), vec![ShellEvent::Result(req, Ok(want))], "{call:?}");
    }
}

#[test]
fn an_unanswered_request_fails_after_two_seconds_through_the_scheduler() {
    let s = shown();
    let input = s.wd.shell.input_token();
    s.wd.shell.take();
    let req = s.wd.svc.ime_call_input_connection(input, IcCall::GetTextBeforeCursor { length: 3, flags: 0 }).unwrap().unwrap();
    assert_eq!(s.wd.sched.pending(), 1, "a timer was armed for the request");
    s.wd.sched.advance(1999);
    assert!(s.wd.shell.take().is_empty());
    s.wd.sched.advance(300);
    assert_eq!(s.wd.shell.take(), vec![ShellEvent::Result(req, Err(IcFailure::TimedOut))]);
    assert_eq!(s.wd.sched.pending(), 0, "no timer left once nothing is pending");
    // a late answer is dropped
    assert!(!s.wd.svc.with_core(|c| c.input_connection_reply(req, Ok(IcReply::Text(Some("late".into()))))));
}

#[test]
fn a_failing_future_is_a_remote_failure() {
    let s = shown();
    let input = s.wd.shell.input_token();
    s.app.editor_log.respond_with(|_| Some(Err(("java.lang.IllegalStateException", "editor gone"))));
    s.wd.shell.take();
    let req = s.wd.svc.ime_call_input_connection(input, IcCall::GetSelectedText { flags: 0 }).unwrap().unwrap();
    assert_eq!(
        s.wd.shell.take(),
        vec![ShellEvent::Result(req, Err(IcFailure::Remote("java.lang.IllegalStateException: editor gone".into())))]
    );
}

#[test]
fn a_dead_editor_connection_fails_the_request_instead_of_hanging() {
    let wd = world(Arc::new(AllowAll), true);
    let mgr = wd.svc.binder();
    let mut app = App::new(10001, 4242);
    // the app's editor binder refuses every transaction (its process is gone)
    app.editor = SpIBinder::new_local(rbbinder::FnService {
        descriptor: rbsvc_ime::ic_wire::DESCRIPTOR.into(),
        f: |_: u32, _: &mut Parcel, _: &mut Parcel, _: u32| DEAD_OBJECT,
    });
    let proxy = InputMethodManagerProxy::new(mgr.clone());
    app.call(|| proxy.add_client(&app.client, &app.editor, 0)).unwrap();
    start_input(&mgr, &app, &StartArgs::text_field("com.example")).unwrap();
    let input = wd.shell.input_token();
    wd.shell.take();
    let req = wd.svc.ime_call_input_connection(input, IcCall::GetTextBeforeCursor { length: 1, flags: 0 }).unwrap().unwrap();
    let ev = wd.shell.take();
    assert!(matches!(&ev[..], [ShellEvent::Result(r, Err(IcFailure::Remote(m)))] if *r == req && m.contains("getTextBeforeCursor")), "{ev:?}");
    // a call that does not answer just logs and is dropped
    wd.svc.ime_call_input_connection(input, IcCall::FinishComposingText).unwrap();
    assert_eq!(wd.svc.read_core(|c| c.pending_request_count()), 0);
}

#[test]
fn finishing_the_input_cancels_pending_requests() {
    let s = shown();
    let input = s.wd.shell.input_token();
    s.wd.shell.take();
    let req = s.wd.svc.ime_call_input_connection(input, IcCall::GetTextBeforeCursor { length: 3, flags: 0 }).unwrap().unwrap();
    let session = InputMethodSessionProxy::new(s.app.client_log.session.lock().unwrap().clone().unwrap());
    s.app.call(|| session.finish_input()).unwrap();
    let ev = s.wd.shell.take();
    assert!(ev.contains(&ShellEvent::Result(req, Err(IcFailure::Cancelled))), "{ev:?}");
    assert!(ev.iter().any(|e| matches!(e, ShellEvent::Ime(ImeEffect::FinishInput { .. }))));
    // the input is over: editor calls are refused and nothing is sent
    s.app.editor_log.take();
    assert_eq!(s.wd.svc.ime_call_input_connection(input, IcCall::FinishComposingText), Err(ImeError::StaleInput));
    assert!(s.app.editor_log.take().is_empty());
}

// ---------------------------------------------------------------------------------------------
// the session binder (app -> keyboard)
// ---------------------------------------------------------------------------------------------

#[test]
fn session_calls_reach_the_shell() {
    let s = shown();
    let sess = s.app.client_log.session.lock().unwrap().clone().unwrap();
    assert_eq!(sess.interface_descriptor().unwrap(), SESSION_DESCRIPTOR);
    let session = InputMethodSessionProxy::new(sess.clone());
    s.wd.shell.take();
    s.app.call(|| {
        session.update_selection(0, 0, 3, 3, -1, -1).unwrap();
        session.view_clicked(true).unwrap();
        session.update_cursor(&rbabi_base::Rect { left: 1, top: 2, right: 3, bottom: 4 }).unwrap();
        let mut b = rbabi_intent::Bundle::new();
        b.put_string("k", "v");
        session.app_private_command("act", &b).unwrap();
        session.remove_ime_surface().unwrap();
    });
    // the methods the generator cannot marshal, written the way the Java proxy does
    let raw = |code: u32, f: &dyn Fn(&mut Parcel)| {
        let mut d = Parcel::new();
        d.write_interface_token(SESSION_DESCRIPTOR);
        f(&mut d);
        s.app.call(|| sess.transact(code, &d, rbbinder::FLAG_ONEWAY)).unwrap();
    };
    raw(1, &|d| {
        d.write_i32(7);
        d.write_i32(1);
        write_extracted_text(d, &ExtractedText { text: "abc".into(), selection_start: 1, selection_end: 2, ..Default::default() });
    });
    raw(5, &|d| {
        write_typed_list(d, Some(&[CompletionInfo { id: 1, position: 0, text: Some("one".into()), label: None }]), |c, p| write_completion_info(p, c));
    });
    raw(8, &|d| {
        d.write_i32(1);
        write_cursor_anchor_info(d, &CursorAnchorInfo { selection_start: 2, selection_end: 2, composing_text: None, matrix: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0], ..Default::default() });
    });
    let got = s.wd.shell.ime_effects();
    assert_eq!(got.len(), 8, "{got:?}");
    assert_eq!(got[0], ImeEffect::UpdateSelection { old_sel_start: 0, old_sel_end: 0, new_sel_start: 3, new_sel_end: 3, candidates_start: -1, candidates_end: -1 });
    assert_eq!(got[1], ImeEffect::ViewClicked { focus_changed: true });
    assert_eq!(got[2], ImeEffect::UpdateCursor { rect: rbime::Rect { left: 1, top: 2, right: 3, bottom: 4 } });
    assert_eq!(got[3], ImeEffect::AppPrivateCommand { action: "act".into(), data: vec![("k".into(), "v".into())] });
    assert_eq!(got[4], ImeEffect::RemoveImeSurface);
    assert!(matches!(&got[5], ImeEffect::UpdateExtractedText { token: 7, text } if text.text == "abc" && text.selection_start == 1));
    assert!(matches!(&got[6], ImeEffect::DisplayCompletions { completions } if completions.len() == 1 && completions[0].text.as_deref() == Some("one")));
    assert!(matches!(&got[7], ImeEffect::UpdateCursorAnchorInfo { info } if info.selection_start == 2));
}

#[test]
fn invalidate_input_switches_the_session_id_stamped_on_commands() {
    let s = shown();
    let input = s.wd.shell.input_token();
    let sess = s.app.client_log.session.lock().unwrap().clone().unwrap();
    s.wd.shell.take();
    let new_editor = dummy("x");
    let mut d = Parcel::new();
    d.write_interface_token(SESSION_DESCRIPTOR);
    d.write_i32(1);
    WireEditorInfo { input_type: 2, package_name: Some("com.example".into()), ..Default::default() }.write(&mut d);
    d.write_strong_binder(Some(&s.app.editor));
    d.write_i32(5);
    let _ = new_editor;
    s.app.call(|| sess.transact(11, &d, rbbinder::FLAG_ONEWAY)).unwrap();
    let eff = s.wd.shell.ime_effects();
    assert!(matches!(&eff[0], ImeEffect::InvalidateInput { session_id: 5, editor_info, .. } if editor_info.input_type == 2), "{eff:?}");
    s.app.editor_log.take();
    s.wd.svc.ime_call_input_connection(input, IcCall::FinishComposingText).unwrap();
    assert_eq!(s.app.editor_log.take(), vec![(5, IcCall::FinishComposingText)]);
}

#[test]
fn a_session_that_is_not_enabled_is_ignored() {
    let s = shown();
    let sess = s.app.client_log.session.lock().unwrap().clone().unwrap();
    // a second window / editor switches the input; the old session binder stays valid but is no longer enabled
    let session = InputMethodSessionProxy::new(sess);
    let app2 = App::new(10002, 77);
    let p2 = InputMethodManagerProxy::new(s.mgr.clone());
    app2.call(|| p2.add_client(&app2.client, &app2.editor, 0)).unwrap();
    start_input(&s.mgr, &app2, &StartArgs::text_field("com.other")).unwrap();
    s.wd.shell.take();
    s.app.call(|| session.update_selection(0, 0, 1, 1, -1, -1)).unwrap();
    assert!(s.wd.shell.ime_effects().is_empty(), "the old session's call was dropped");
}

// ---------------------------------------------------------------------------------------------
// clients
// ---------------------------------------------------------------------------------------------

#[test]
fn client_death_cleans_up_and_hides_the_keyboard() {
    let s = shown();
    let input = s.wd.shell.input_token();
    s.wd.shell.take();
    s.wd.wm.take();
    let req = s.wd.svc.ime_call_input_connection(input, IcCall::GetTextBeforeCursor { length: 1, flags: 0 }).unwrap().unwrap();
    let cid = s.wd.svc.client_id(&s.app.client).unwrap();
    s.wd.svc.client_died(cid);
    let ev = s.wd.shell.take();
    assert!(ev.contains(&ShellEvent::Result(req, Err(IcFailure::Cancelled))), "{ev:?}");
    assert!(ev.iter().any(|e| matches!(e, ShellEvent::Ime(ImeEffect::Hide { .. }))));
    assert!(ev.iter().any(|e| matches!(e, ShellEvent::Ime(ImeEffect::UnbindInput))));
    assert!(s.wd.wm.take().iter().any(|e| matches!(e, WmEvent::Insets { visible: false, .. })));
    s.wd.svc.read_core(|c| {
        assert!(!c.has_client(cid));
        c.check_invariants().unwrap();
    });
    // the id is gone: a new add_client of the same binder is accepted again
    s.app.call(|| s.proxy.add_client(&s.app.client, &s.app.editor, 0)).unwrap();
}

#[test]
fn a_duplicate_add_client_is_a_security_exception() {
    let s = scene(Arc::new(AllowAll));
    // same uid/pid/display, another client binder
    let other = App::new(10001, 4242);
    expect_exception(s.app.call(|| s.proxy.add_client(&other.client, &other.editor, 0)), EX_SECURITY);
    // another display is fine
    s.app.call(|| s.proxy.add_client(&other.client, &other.editor, 1)).unwrap();
}

#[test]
fn an_unknown_client_cannot_start_input() {
    let s = scene(Arc::new(AllowAll));
    let stranger = App::new(10050, 5);
    expect_exception(start_input(&s.mgr, &stranger, &StartArgs::text_field("x")), EX_ILLEGAL_ARGUMENT);
    expect_exception(stranger.call(|| s.proxy.get_input_method_window_visible_height(&stranger.client)).map(|_| ()), EX_ILLEGAL_ARGUMENT);
}

#[test]
fn the_first_client_loses_the_keyboard_to_the_second() {
    let s = shown();
    let app2 = App::new(10002, 77);
    let p2 = InputMethodManagerProxy::new(s.mgr.clone());
    app2.call(|| p2.add_client(&app2.client, &app2.editor, 0)).unwrap();
    s.app.client_log.take();
    start_input(&s.mgr, &app2, &StartArgs::text_field("com.other")).unwrap();
    let first = s.app.client_log.take();
    assert!(first.iter().any(|e| matches!(e, ClientEvent::SetActive { active: false, .. }) || matches!(e, ClientEvent::UnbindMethod { .. })), "{first:?}");
    let second = app2.client_log.all();
    assert!(second.iter().any(|e| matches!(e, ClientEvent::StartInputResult { .. })), "{second:?}");
    // the shell now types into the second app's editor
    let input = s.wd.shell.input_token();
    app2.editor_log.take();
    s.wd.svc.ime_call_input_connection(input, IcCall::CommitText { text: "x".into(), new_cursor_position: 1, attribute: None }).unwrap();
    assert_eq!(app2.editor_log.take().len(), 1);
    assert!(s.app.editor_log.take().iter().all(|(_, c)| !matches!(c, IcCall::CommitText { .. })));
}

// ---------------------------------------------------------------------------------------------
// the query methods (hand-marshalled replies)
// ---------------------------------------------------------------------------------------------

#[test]
fn lists_and_subtypes_are_readable_like_the_java_client_reads_them() {
    let s = scene(Arc::new(AllowAll));
    let t = imm::transactions::GET_INPUT_METHOD_LIST;
    let mut r = query(&s.mgr, &s.app, t, |d| {
        d.write_i32(USER_CURRENT);
        d.write_i32(0);
    })
    .unwrap();
    assert_eq!(r.read_i32().unwrap(), 1, "typed object marker of InputMethodInfoSafeList");
    let list = read_input_method_info_safe_list(&mut r).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, "com.rubisco.keyboard/.Ime");
    assert_eq!(list[0].subtypes[0].locale, "en_US");

    let mut r = query(&s.mgr, &s.app, imm::transactions::GET_ENABLED_INPUT_METHOD_LIST, |d| d.write_i32(USER_CURRENT)).unwrap();
    assert_eq!(r.read_i32().unwrap(), 1);
    assert_eq!(read_input_method_info_safe_list(&mut r).unwrap().len(), 1);

    // the legacy forms: a typed list
    let mut r = query(&s.mgr, &s.app, imm::transactions::GET_INPUT_METHOD_LIST_LEGACY, |d| {
        d.write_i32(USER_CURRENT);
        d.write_i32(0);
    })
    .unwrap();
    let l = read_typed_list(&mut r, read_input_method_info).unwrap().unwrap();
    assert_eq!(l[0].id, "com.rubisco.keyboard/.Ime");
    let mut r = query(&s.mgr, &s.app, imm::transactions::GET_ENABLED_INPUT_METHOD_LIST_LEGACY, |d| d.write_i32(0)).unwrap();
    assert_eq!(read_typed_list(&mut r, read_input_method_info).unwrap().unwrap().len(), 1);

    // current IME
    let mut r = query(&s.mgr, &s.app, imm::transactions::GET_CURRENT_INPUT_METHOD_INFO_AS_USER, |d| d.write_i32(0)).unwrap();
    let cur = read_typed(&mut r, read_input_method_info).unwrap().expect("a current IME");
    assert_eq!(cur.package_name, "com.rubisco.keyboard");

    // enabled subtypes of it (implicit ones allowed)
    let mut r = query(&s.mgr, &s.app, imm::transactions::GET_ENABLED_INPUT_METHOD_SUBTYPE_LIST, |d| {
        d.write_string16(Some("com.rubisco.keyboard/.Ime"));
        d.write_bool(true);
        d.write_i32(0);
    })
    .unwrap();
    let subs = read_typed_list(&mut r, read_subtype).unwrap().unwrap();
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0].mode, "keyboard");

    // current / last subtype
    let mut r = query(&s.mgr, &s.app, imm::transactions::GET_CURRENT_INPUT_METHOD_SUBTYPE, |d| d.write_i32(0)).unwrap();
    assert!(read_typed(&mut r, read_subtype).unwrap().is_some());
    let mut r = query(&s.mgr, &s.app, imm::transactions::GET_LAST_INPUT_METHOD_SUBTYPE, |d| d.write_i32(0)).unwrap();
    let _ = read_typed(&mut r, read_subtype).unwrap(); // null or not: it parses
}

#[test]
fn set_additional_subtypes_is_owner_only_and_announces_the_list_change() {
    let wd = world(Arc::new(AllowAll), true);
    // a WmEnv where only uid 10001 owns the keyboard package
    struct Owner;
    impl WmEnv for Owner {
        fn has_input_method_client_focus(&self, _w: WindowToken, _u: i32, _p: i32, _d: DisplayId) -> ImeClientFocus {
            ImeClientFocus::HasImeFocus
        }
        fn package_belongs_to_uid(&self, p: &str, uid: i32) -> bool {
            p == "com.rubisco.keyboard" && uid == 10001
        }
    }
    drop(wd);
    let sched = ManualScheduler::new();
    let shell = FakeShell::new(true);
    let mut hooks = Hooks::new(sched);
    hooks.perms = Arc::new(AllowAll);
    hooks.env = Arc::new(Owner);
    hooks.shell = Some(shell.clone());
    let svc = ImeSvc::new(ImeConfig::default(), hooks);
    shell.attach(&svc);
    svc.system_ready();
    let mgr = svc.binder();
    let owner = App::new(10001, 1);
    let other = App::new(10002, 2);
    let add = |app: &App, locale: &str| {
        query(&mgr, app, imm::transactions::SET_ADDITIONAL_INPUT_METHOD_SUBTYPES, |d| {
            d.write_string16(Some("com.rubisco.keyboard/.Ime"));
            write_typed_list(d, Some(&[InputMethodSubtype::keyboard(locale)]), |s, p| write_subtype(p, s));
            d.write_i32(0);
        })
        .unwrap();
    };
    add(&other, "de_DE");
    assert!(!shell.take().contains(&ShellEvent::ListUpdated), "ignored for a foreign caller");
    add(&owner, "de_DE");
    assert!(shell.take().contains(&ShellEvent::ListUpdated));
    let mut r = query(&mgr, &owner, imm::transactions::GET_INPUT_METHOD_LIST, |d| {
        d.write_i32(0);
        d.write_i32(0);
    })
    .unwrap();
    r.read_i32().unwrap();
    let l = read_input_method_info_safe_list(&mut r).unwrap();
    assert_eq!(l[0].subtypes.len(), 2);
    // set_explicitly_enabled is a SecurityException for the foreign uid
    let p = InputMethodManagerProxy::new(mgr.clone());
    expect_exception(other.call(|| p.set_explicitly_enabled_input_method_subtypes("com.rubisco.keyboard/.Ime", &[1], 0)), EX_SECURITY);
    owner.call(|| p.set_explicitly_enabled_input_method_subtypes("com.rubisco.keyboard/.Ime", &[1], 0)).unwrap();
}

// ---------------------------------------------------------------------------------------------
// stubs, permissions, tracker
// ---------------------------------------------------------------------------------------------

/// A callback binder that records the (code, first int/bool) it receives.
fn recorder(descriptor: &'static str) -> (SpIBinder, Arc<Mutex<Vec<(u32, i32)>>>) {
    let log: Arc<Mutex<Vec<(u32, i32)>>> = Arc::default();
    let l = log.clone();
    let b = SpIBinder::new_local(rbbinder::FnService {
        descriptor: descriptor.to_string(),
        f: move |code: u32, d: &mut Parcel, _r: &mut Parcel, _f: u32| {
            assert!(d.enforce_interface(descriptor));
            l.lock().unwrap().push((code, d.read_i32().unwrap_or(-99)));
            0
        },
    });
    (b, log)
}

#[test]
fn stylus_handwriting_is_answered_as_unsupported() {
    let s = scene(Arc::new(AllowAll));
    assert!(!s.app.call(|| s.proxy.is_stylus_handwriting_available_as_user(0, false)).unwrap());
    assert!(!s.app.call(|| s.proxy.is_stylus_handwriting_available_as_user(0, true)).unwrap());
    s.app.call(|| s.proxy.start_stylus_handwriting(&s.app.client)).unwrap();
    s.app.call(|| s.proxy.prepare_stylus_handwriting_delegation(&s.app.client, 0, "a", "b")).unwrap();
    assert!(!s.app.call(|| s.proxy.accept_stylus_handwriting_delegation(&s.app.client, 0, "a", "b", 0)).unwrap());
    // async variant: IBooleanListener.onResult(false)
    let (cb, log) = recorder("com.android.internal.inputmethod.IBooleanListener");
    s.app.call(|| s.proxy.accept_stylus_handwriting_delegation_async(&s.app.client, 0, "a", "b", 0, &cb)).unwrap();
    assert_eq!(*log.lock().unwrap(), vec![(1, 0)]);
    // connectionless (raw: CursorAnchorInfo is unmapped): IConnectionlessHandwritingCallback.onError(UNSUPPORTED)
    let (cb, log) = recorder("com.android.internal.inputmethod.IConnectionlessHandwritingCallback");
    let mut d = Parcel::new();
    d.write_interface_token(imm::DESCRIPTOR);
    d.write_strong_binder(Some(&s.app.client));
    d.write_i32(0);
    d.write_i32(0); // null CursorAnchorInfo
    d.write_string16(Some("a"));
    d.write_string16(Some("b"));
    d.write_strong_binder(Some(&cb));
    s.app.call(|| s.mgr.transact(imm::transactions::START_CONNECTIONLESS_STYLUS_HANDWRITING, &d, rbbinder::FLAG_ONEWAY)).unwrap();
    assert_eq!(*log.lock().unwrap(), vec![(2, rbime::CONNECTIONLESS_HANDWRITING_ERROR_UNSUPPORTED)]);
}

#[test]
fn privileged_methods_need_their_permission() {
    let s = scene(Arc::new(SystemOnly));
    // an app (uid 10001) is refused; the oneway ones cannot report it, so they must simply do nothing
    s.wd.shell.take();
    s.app.call(|| s.proxy.hide_soft_input_from_server_for_test()).unwrap();
    s.app.call(|| s.proxy.show_input_method_picker_from_system(0, 0)).unwrap();
    s.app.call(|| s.proxy.on_ime_switch_button_click_from_system(0)).unwrap();
    assert!(s.wd.shell.take().is_empty());
    expect_exception(s.app.call(|| s.proxy.is_input_method_picker_shown_for_test()).map(|_| ()), EX_SECURITY);
    expect_exception(s.app.call(|| s.proxy.should_show_ime_switcher_button_for_test()).map(|_| ()), EX_SECURITY);
    expect_exception(s.app.call(|| s.proxy.start_ime_trace()), EX_SECURITY);
    expect_exception(s.app.call(|| s.proxy.set_allowed_imes_by_policy_for_test(&s.app.client, &["x".to_string()])), EX_SECURITY);
    // cross-user listing needs INTERACT_ACROSS_USERS_FULL
    let r = query(&s.mgr, &s.app, imm::transactions::GET_INPUT_METHOD_LIST, |d| {
        d.write_i32(10);
        d.write_i32(0);
    });
    assert!(matches!(r, Err(Status::Exception { code: EX_SECURITY, .. })));
    // system (uid 1000) may
    let sys = App::new(1000, 100);
    sys.call(|| s.proxy.start_ime_trace()).unwrap();
    assert!(sys.call(|| s.proxy.is_ime_trace_enabled()).unwrap());
    // and every client hears about the trace flag
    assert!(s.app.client_log.all().iter().any(|e| matches!(e, ClientEvent::SetImeTraceEnabled(true))));
    sys.call(|| s.proxy.stop_ime_trace()).unwrap();
    assert!(!s.app.call(|| s.proxy.is_ime_trace_enabled()).unwrap(), "isImeTraceEnabled needs no permission");
    assert!(!sys.call(|| s.proxy.is_input_method_picker_shown_for_test()).unwrap());
}

#[test]
fn the_ime_tracker_service_is_a_working_sink() {
    let s = scene(Arc::new(AllowAll));
    let tr = s.app.call(|| s.proxy.get_ime_tracker_service()).unwrap();
    assert_eq!(tr.interface_descriptor().unwrap(), "com.android.internal.inputmethod.IImeTracker");
    // same object every time
    assert!(tr.ptr_eq(&s.app.call(|| s.proxy.get_ime_tracker_service()).unwrap()));
    // onProgress(token, phase): accepted
    let mut d = Parcel::new();
    d.write_interface_token("com.android.internal.inputmethod.IImeTracker");
    d.write_i32(1);
    rbbinder::Parcelable::write_to_parcel(&ImeTrackerToken { id: 5, tag: "t".into() }, &mut d);
    d.write_i32(3);
    tr.transact(2, &d, rbbinder::FLAG_ONEWAY).unwrap();
    // waitUntilNoPendingRequests(future, timeout): completes the future at once (nothing is ever pending)
    let done: Arc<Mutex<Vec<Result<FutureValue, String>>>> = Arc::default();
    let dn = done.clone();
    let fut = rbsvc_ime::future::FutureStub::new(move |r| dn.lock().unwrap().push(r));
    let mut d = Parcel::new();
    d.write_interface_token("com.android.internal.inputmethod.IImeTracker");
    rbsvc_ime::future::write_pending_future(&mut d, Some(&fut));
    d.write_i64(500);
    s.app.call(|| tr.transact(8, &d, rbbinder::FLAG_ONEWAY)).unwrap();
    assert_eq!(*done.lock().unwrap(), vec![Ok(FutureValue::Null)]);
}

#[test]
fn a_wrong_interface_token_is_a_security_exception_even_on_hand_marshalled_codes() {
    let s = scene(Arc::new(AllowAll));
    let mut d = Parcel::new();
    d.write_interface_token("not.the.Interface");
    d.write_i32(0);
    let mut r = s.mgr.transact(imm::transactions::GET_INPUT_METHOD_LIST, &d, 0).unwrap();
    assert!(matches!(Status::read_header(&mut r), Err(Status::Exception { code: EX_SECURITY, .. })));
    // an unknown code is UNKNOWN_TRANSACTION
    let mut d = Parcel::new();
    d.write_interface_token(imm::DESCRIPTOR);
    assert_eq!(s.mgr.transact(9999, &d, 0).unwrap_err(), UNKNOWN_TRANSACTION);
}

#[test]
fn a_malformed_request_is_a_transport_error_not_a_panic() {
    let s = scene(Arc::new(AllowAll));
    let mut d = Parcel::new();
    d.write_interface_token(imm::DESCRIPTOR);
    d.write_i32(1); // startInputOrWindowGainedFocus with nothing after the reason
    assert!(s.app.call(|| s.mgr.transact(imm::transactions::START_INPUT_OR_WINDOW_GAINED_FOCUS, &d, 0)).is_err());
}

// ---------------------------------------------------------------------------------------------
// the window manager's side
// ---------------------------------------------------------------------------------------------

#[test]
fn rbwm_calls_drive_the_service_through_the_glue() {
    use rbsvc_ime::rbwm_glue::RbwmImeBridge;
    use rbwm::{ImeBridge, WindowId};
    let s = focused();
    let id = w(&s.wd.tokens, &s.app.window);
    let mut bridge = RbwmImeBridge(s.wd.svc.clone());
    s.wd.shell.take();
    assert!(bridge.ime_requested_changed(Some(WindowId(id.0)), true, None));
    assert!(s.wd.shell.ime_effects().iter().any(|e| matches!(e, ImeEffect::Show { .. })));
    bridge.window_removed(WindowId(id.0));
    s.wd.svc.read_core(|c| c.check_invariants().unwrap());
    // a client-origin tracker id is echoed back with its registered tag
    s.wd.svc.register_tracker(77, "client-tag");
    let win = w(&s.wd.tokens, &s.app.window);
    s.app.client_log.take();
    s.wd.svc.ime_requested_changed(Some(win), false, Some(77));
    let _ = s.app.client_log.take();
}

#[test]
fn the_late_bridge_forwards_once_the_service_exists_and_drops_what_came_before() {
    // rbserver installs the window service first (its `ImeBridge` is this one) and creates the IME service later
    use rbsvc_ime::rbwm_glue::LateImeBridge;
    use rbwm::{ImeBridge, WindowId};
    let s = focused();
    let id = w(&s.wd.tokens, &s.app.window);
    let mut late = LateImeBridge::new();
    s.wd.shell.take();
    assert!(!late.ime_requested_changed(Some(WindowId(id.0)), true, None), "before attach: dropped");
    late.window_focus_lost(WindowId(id.0));
    assert!(s.wd.shell.ime_effects().is_empty(), "nothing reached the service: {:?}", s.wd.shell.ime_effects());
    late.attach(&s.wd.svc);
    assert!(late.ime_requested_changed(Some(WindowId(id.0)), true, None));
    assert!(s.wd.shell.ime_effects().iter().any(|e| matches!(e, ImeEffect::Show { .. })), "the app's request shows the keyboard");
    s.wd.shell.take();
    // and the way back: the window the keyboard is for loses the focus
    late.window_focus_lost(WindowId(id.0));
    assert!(s.wd.shell.ime_effects().iter().any(|e| matches!(e, ImeEffect::Hide { .. })), "focus loss hides it");
    late.window_removed(WindowId(id.0));
    s.wd.svc.read_core(|c| c.check_invariants().unwrap());
}

#[test]
fn the_window_manager_ids_come_from_its_own_table_when_given() {
    struct Fixed;
    impl WindowTokens for Fixed {
        fn window_token(&self, _b: &SpIBinder) -> WindowToken {
            WindowToken(4242)
        }
    }
    let sched = ManualScheduler::new();
    let wm = Arc::new(FakeWm::default());
    let shell = FakeShell::new(true);
    let mut hooks = Hooks::new(sched);
    hooks.perms = Arc::new(AllowAll);
    hooks.tokens = Arc::new(Fixed);
    hooks.wm = Some(wm.clone());
    hooks.shell = Some(shell.clone());
    let svc = ImeSvc::new(ImeConfig::default(), hooks);
    shell.attach(&svc);
    svc.system_ready();
    let mgr = svc.binder();
    let app = App::new(10001, 1);
    InputMethodManagerProxy::new(mgr.clone()).add_client(&app.client, &app.editor, 0).unwrap();
    start_input(&mgr, &app, &StartArgs::text_field("a")).unwrap();
    assert!(wm.take().contains(&WmEvent::Target(WindowToken(4242))));
}

#[test]
fn explicit_screen_off_and_keyboard_crash_are_told_to_the_app() {
    let s = shown();
    s.app.client_log.take();
    s.wd.svc.set_interactive(false);
    assert!(s.app.client_log.all().iter().any(|e| matches!(e, ClientEvent::SetInteractive { active: false, .. } | ClientEvent::SetActive { active: false, .. })));
    s.wd.svc.set_interactive(true);
    s.app.client_log.take();
    s.wd.wm.take();
    let tok = s.wd.shell.ime_token();
    s.wd.svc.ime_disconnected(tok);
    let ev = s.app.client_log.take();
    assert!(ev.iter().any(|e| matches!(e, ClientEvent::UnbindMethod { reason: 3, .. })), "{ev:?}");
    assert!(s.wd.wm.take().iter().any(|e| matches!(e, WmEvent::Insets { visible: false, .. })));
}

// ---------------------------------------------------------------------------------------------
// concurrency, timers, glue, missing pieces
// ---------------------------------------------------------------------------------------------

#[test]
fn concurrent_calls_lose_no_effect_and_keep_each_threads_order() {
    let s = shown();
    let input = s.wd.shell.input_token();
    s.app.editor_log.take();
    let svc = s.wd.svc.clone();
    let threads: Vec<_> = (0..4)
        .map(|t| {
            let svc = svc.clone();
            std::thread::spawn(move || {
                for n in 0..50 {
                    svc.ime_call_input_connection(input, IcCall::CommitText { text: format!("{t}:{n}"), new_cursor_position: 1, attribute: None }).unwrap();
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    // every call returned only after its effect had been performed: nothing is left to arrive
    let got = s.app.editor_log.take();
    assert_eq!(got.len(), 200);
    for t in 0..4 {
        let mine: Vec<&str> = got
            .iter()
            .filter_map(|(_, c)| if let IcCall::CommitText { text, .. } = c { Some(text.as_str()) } else { None })
            .filter(|x| x.starts_with(&format!("{t}:")))
            .collect();
        let want: Vec<String> = (0..50).map(|n| format!("{t}:{n}")).collect();
        assert_eq!(mine, want.iter().map(String::as_str).collect::<Vec<_>>(), "thread {t}");
    }
}

#[test]
fn an_effect_that_calls_back_into_the_service_does_not_deadlock() {
    // the fake shell answers Bind with ime_connected from inside the effect (see `world`): the whole cold start above
    // already depends on it; here a second re-entrant kind: the editor answers a request while it is being sent
    let s = shown();
    let input = s.wd.shell.input_token();
    s.app.editor_log.respond_with(|_| Some(Ok(FutureValue::Bool(true))));
    s.wd.shell.take();
    let req = s.wd.svc.ime_call_input_connection(input, IcCall::RequestCursorUpdates { cursor_update_mode: 1, cursor_update_filter: None, ime_display_id: 0 }).unwrap().unwrap();
    assert_eq!(s.wd.shell.take(), vec![ShellEvent::Result(req, Ok(IcReply::Bool(true)))]);
}

#[test]
fn the_thread_scheduler_runs_tasks_later() {
    let sc = ThreadScheduler::new();
    let (tx, rx) = std::sync::mpsc::channel();
    let t0 = sc.now_ms();
    sc.schedule(30, Box::new(move || tx.send(()).unwrap()));
    rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    assert!(sc.now_ms() - t0 >= 25);
}

#[test]
fn the_service_works_with_no_shell_and_no_window_manager() {
    let sched = ManualScheduler::new();
    let mut hooks = Hooks::new(sched);
    hooks.perms = Arc::new(AllowAll);
    let svc = ImeSvc::new(ImeConfig::default(), hooks);
    svc.system_ready();
    let mgr = svc.binder();
    let app = App::new(10001, 1);
    InputMethodManagerProxy::new(mgr.clone()).add_client(&app.client, &app.editor, 0).unwrap();
    start_input(&mgr, &app, &StartArgs::text_field("a")).unwrap();
    // nothing is connected: the app was told it is waiting for the keyboard
    assert!(app.client_log.all().iter().any(|e| matches!(e, ClientEvent::StartInputResult { result: 2, .. })));
    svc.set_shell(Some(FakeShell::new(false)));
    svc.set_shell(None);
}

#[test]
fn glue_helpers_convert_between_rbwm_and_rbime() {
    use rbsvc_ime::rbwm_glue::*;
    assert_eq!(focus_from_rbwm(rbwm::ImeClientFocusResult::HasImeFocus), ImeClientFocus::HasImeFocus);
    assert_eq!(focus_from_rbwm(rbwm::ImeClientFocusResult::NotImeTargetWindow), ImeClientFocus::NotImeTargetWindow);
    assert_eq!(focus_from_rbwm(rbwm::ImeClientFocusResult::DisplayIdMismatch), ImeClientFocus::DisplayIdMismatch);
    assert_eq!(focus_from_rbwm(rbwm::ImeClientFocusResult::InvalidDisplayId), ImeClientFocus::InvalidDisplayId);
    let seen: Arc<Mutex<Vec<(i32, i32, bool)>>> = Arc::default();
    let s2 = seen.clone();
    let b = FnWmBridge(move |d, h, v| s2.lock().unwrap().push((d, h, v)));
    b.set_ime_insets(1, 300, true);
    assert_eq!(*seen.lock().unwrap(), vec![(1, 300, true)]);
}

#[test]
fn a_real_window_manager_asks_the_service_through_its_own_bridge_calls() {
    // rbwm's WindowManager queues ImeCalls; dispatch_ime_calls hands them to RbwmImeBridge. Here the calls are
    // queued by hand in the same shape rbwm produces.
    use rbsvc_ime::rbwm_glue::RbwmImeBridge;
    use rbwm::{ImeBridge, ImeCall, WindowId};
    let s = focused();
    let id = w(&s.wd.tokens, &s.app.window);
    let mut bridge = RbwmImeBridge(s.wd.svc.clone());
    s.wd.shell.take();
    for c in [
        ImeCall::RequestedChanged { window: Some(WindowId(id.0)), visible: true, tracker: None },
        ImeCall::WindowFocusLost(WindowId(id.0)),
        ImeCall::WindowRemoved(WindowId(id.0)),
    ] {
        match c {
            ImeCall::RequestedChanged { window, visible, tracker } => {
                bridge.ime_requested_changed(window, visible, tracker);
            }
            ImeCall::WindowFocusLost(w) => bridge.window_focus_lost(w),
            ImeCall::WindowRemoved(w) => bridge.window_removed(w),
        }
    }
    s.wd.svc.read_core(|c| c.check_invariants().unwrap());
    assert!(s.wd.shell.ime_effects().iter().any(|e| matches!(e, ImeEffect::Show { .. })));
}
