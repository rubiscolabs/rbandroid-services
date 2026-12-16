//! IME <-> app traffic: text commits through `IRemoteInputConnection`, request/response correlation,
//! stale inputs, and the app -> IME `IInputMethodSession` calls.

use super::harness::*;
use crate::*;

fn opened() -> T {
    let mut t = T::new();
    t.client(1);
    t.open(Start::new(1, 100));
    t.fx();
    t
}

#[test]
fn committed_text_goes_to_the_apps_input_connection() {
    let mut t = opened();
    let tok = t.input_token();
    t.svc.ime_commit_text(tok, "héllo", 1).unwrap();
    let calls = T::ic_calls(&t.fx());
    assert_eq!(calls.len(), 1);
    let (conn, session_id, call, req) = &calls[0];
    assert_eq!(*conn, ConnectionId(10));
    assert_eq!(*session_id, 0, "a fresh RemoteInputConnectionImpl starts at session 0");
    assert_eq!(*call, IcCall::CommitText { text: "héllo".into(), new_cursor_position: 1, attribute: None });
    assert_eq!(*req, None, "commitText is fire-and-forget");
    assert_eq!(call.method_name(), "commitText");
}

#[test]
fn typing_with_composition_is_a_sequence_of_calls_in_order() {
    // what a keyboard does while the user types "cat" then picks the suggestion and deletes a char
    let mut t = opened();
    let tok = t.input_token();
    t.svc.ime_begin_batch_edit(tok).unwrap();
    t.svc.ime_set_composing_text(tok, "c", 1).unwrap();
    t.svc.ime_set_composing_text(tok, "ca", 1).unwrap();
    t.svc.ime_set_composing_text(tok, "cat", 1).unwrap();
    t.svc.ime_commit_text(tok, "cat ", 1).unwrap();
    t.svc.ime_end_batch_edit(tok).unwrap();
    t.svc.ime_delete_surrounding_text(tok, 1, 0).unwrap();
    t.svc.ime_send_key_event(tok, KeyEvent::soft(KeyEvent::ACTION_DOWN, KeyEvent::KEYCODE_DEL, 5)).unwrap();
    t.svc.ime_send_key_event(tok, KeyEvent::soft(KeyEvent::ACTION_UP, KeyEvent::KEYCODE_DEL, 6)).unwrap();
    t.svc.ime_perform_editor_action(tok, 6).unwrap();
    t.svc.ime_set_selection(tok, 2, 2).unwrap();
    t.svc.ime_finish_composing_text(tok).unwrap();
    let names: Vec<&str> = T::ic_calls(&t.fx()).iter().map(|(_, _, c, _)| c.method_name()).collect();
    assert_eq!(
        names,
        vec![
            "beginBatchEdit",
            "setComposingText",
            "setComposingText",
            "setComposingText",
            "commitText",
            "endBatchEdit",
            "deleteSurroundingText",
            "sendKeyEvent",
            "sendKeyEvent",
            "performEditorAction",
            "setSelection",
            "finishComposingText",
        ]
    );
}

#[test]
fn code_point_deletion_and_with_attribute_variants() {
    let mut t = opened();
    let tok = t.input_token();
    t.svc.ime_delete_surrounding_text_in_code_points(tok, 2, 1).unwrap();
    t.svc
        .ime_call_input_connection(
            tok,
            IcCall::CommitText {
                text: "x".into(),
                new_cursor_position: 1,
                attribute: Some(TextAttribute { text_conversion_suggestions: vec!["y".into()] }),
            },
        )
        .unwrap();
    let names: Vec<&str> = T::ic_calls(&t.fx()).iter().map(|(_, _, c, _)| c.method_name()).collect();
    assert_eq!(names, vec!["deleteSurroundingTextInCodePoints", "commitTextWithTextAttribute"]);
}

#[test]
fn every_call_maps_to_its_aidl_method_and_knows_whether_it_answers() {
    // IRemoteInputConnection.aidl: methods with an AndroidFuture / ResultReceiver
    let all: Vec<(IcCall, &str, bool)> = vec![
        (IcCall::GetTextBeforeCursor { length: 1, flags: 0 }, "getTextBeforeCursor", true),
        (IcCall::GetTextAfterCursor { length: 1, flags: 0 }, "getTextAfterCursor", true),
        (IcCall::GetCursorCapsMode { req_modes: 1 }, "getCursorCapsMode", true),
        (IcCall::GetExtractedText { request: ExtractedTextRequest::default(), flags: 0 }, "getExtractedText", true),
        (IcCall::DeleteSurroundingText { before_length: 1, after_length: 0 }, "deleteSurroundingText", false),
        (IcCall::DeleteSurroundingTextInCodePoints { before_length: 1, after_length: 0 }, "deleteSurroundingTextInCodePoints", false),
        (IcCall::SetComposingText { text: "a".into(), new_cursor_position: 1, attribute: None }, "setComposingText", false),
        (
            IcCall::SetComposingText { text: "a".into(), new_cursor_position: 1, attribute: Some(TextAttribute::default()) },
            "setComposingTextWithTextAttribute",
            false,
        ),
        (IcCall::FinishComposingText, "finishComposingText", false),
        (IcCall::CommitText { text: "a".into(), new_cursor_position: 1, attribute: None }, "commitText", false),
        (
            IcCall::CommitText { text: "a".into(), new_cursor_position: 1, attribute: Some(TextAttribute::default()) },
            "commitTextWithTextAttribute",
            false,
        ),
        (
            IcCall::CommitCompletion { completion: CompletionInfo { id: 1, position: 0, text: None, label: None } },
            "commitCompletion",
            false,
        ),
        (
            IcCall::CommitCorrection { correction: CorrectionInfo { offset: 0, old_text: "a".into(), new_text: "b".into() } },
            "commitCorrection",
            false,
        ),
        (IcCall::SetSelection { start: 0, end: 0 }, "setSelection", false),
        (IcCall::PerformEditorAction { action_code: 3 }, "performEditorAction", false),
        (IcCall::PerformContextMenuAction { id: 1 }, "performContextMenuAction", false),
        (IcCall::BeginBatchEdit, "beginBatchEdit", false),
        (IcCall::EndBatchEdit, "endBatchEdit", false),
        (IcCall::SendKeyEvent { event: KeyEvent::default() }, "sendKeyEvent", false),
        (IcCall::ClearMetaKeyStates { states: 0 }, "clearMetaKeyStates", false),
        (IcCall::PerformSpellCheck, "performSpellCheck", false),
        (IcCall::PerformPrivateCommand { action: "a".into(), data: vec![] }, "performPrivateCommand", false),
        (IcCall::SetComposingRegion { start: 0, end: 1, attribute: None }, "setComposingRegion", false),
        (
            IcCall::SetComposingRegion { start: 0, end: 1, attribute: Some(TextAttribute::default()) },
            "setComposingRegionWithTextAttribute",
            false,
        ),
        (IcCall::GetSelectedText { flags: 0 }, "getSelectedText", true),
        (IcCall::RequestCursorUpdates { cursor_update_mode: 1, cursor_update_filter: None, ime_display_id: 0 }, "requestCursorUpdates", true),
        (
            IcCall::RequestCursorUpdates { cursor_update_mode: 1, cursor_update_filter: Some(2), ime_display_id: 0 },
            "requestCursorUpdatesWithFilter",
            true,
        ),
        (IcCall::RequestTextBoundsInfo { bounds: RectF::default() }, "requestTextBoundsInfo", true),
        (
            IcCall::CommitContent {
                info: InputContentInfo { content_uri: "content://x".into(), description_mime_types: vec![], link_uri: None },
                flags: 0,
                opts: vec![],
            },
            "commitContent",
            true,
        ),
        (IcCall::GetSurroundingText { before_length: 1, after_length: 1, flags: 0 }, "getSurroundingText", true),
        (IcCall::SetImeConsumesInput { ime_consumes_input: true }, "setImeConsumesInput", false),
        (
            IcCall::ReplaceText { start: 0, end: 1, text: "x".into(), new_cursor_position: 1, attribute: None },
            "replaceText",
            false,
        ),
    ];
    let mut t = opened();
    let tok = t.input_token();
    let expected_pending = all.iter().filter(|(_, _, r)| *r).count();
    assert_eq!(expected_pending, 10);
    for (call, name, replies) in all {
        assert_eq!(call.method_name(), name);
        assert_eq!(call.expects_reply(), replies, "{name}");
        let req = t.svc.ime_call_input_connection(tok, call).unwrap();
        assert_eq!(req.is_some(), replies, "{name}");
    }
    assert_eq!(t.svc.pending_request_count(), expected_pending);
}

#[test]
fn get_text_before_cursor_correlates_request_and_response() {
    let mut t = opened();
    let tok = t.input_token();
    let r1 = t.svc.ime_get_text_before_cursor(tok, 20, 0).unwrap();
    let r2 = t.svc.ime_get_text_after_cursor(tok, 5, 0).unwrap();
    let r3 = t.svc.ime_get_selected_text(tok, 0).unwrap();
    assert!(r1 != r2 && r2 != r3);
    let calls = T::ic_calls(&t.fx());
    assert_eq!(calls.iter().map(|c| c.3).collect::<Vec<_>>(), vec![Some(r1), Some(r2), Some(r3)]);
    assert_eq!(t.svc.pending_method(r1), Some("getTextBeforeCursor"));
    assert_eq!(t.svc.pending_request_count(), 3);

    // the app answers out of order
    assert!(t.svc.input_connection_reply(r3, Ok(IcReply::Text(None))));
    assert!(t.svc.input_connection_reply(r1, Ok(IcReply::Text(Some("hello wor".into())))));
    assert!(t.svc.input_connection_reply(r2, Ok(IcReply::Text(Some("ld".into())))));
    let res = T::ic_results(&t.fx());
    assert_eq!(
        res,
        vec![
            (r3, Ok(IcReply::Text(None))),
            (r1, Ok(IcReply::Text(Some("hello wor".into())))),
            (r2, Ok(IcReply::Text(Some("ld".into())))),
        ]
    );
    assert_eq!(t.svc.pending_request_count(), 0);
    // a second answer for the same request is dropped
    assert!(!t.svc.input_connection_reply(r1, Ok(IcReply::Text(Some("again".into())))));
    assert!(t.fx().is_empty());
    t.assert_ok();
}

#[test]
fn replies_keep_their_types() {
    let mut t = opened();
    let tok = t.input_token();
    let s = t.svc.ime_get_surrounding_text(tok, 3, 3, 0).unwrap();
    let cu = t.svc.ime_request_cursor_updates(tok, 3, Some(1)).unwrap();
    let caps = t.svc.ime_call_input_connection(tok, IcCall::GetCursorCapsMode { req_modes: 0x1000 }).unwrap().unwrap();
    t.fx();
    let st = SurroundingText { text: "abcdef".into(), selection_start: 3, selection_end: 3, offset: 0 };
    t.svc.input_connection_reply(s, Ok(IcReply::SurroundingText(Some(st.clone()))));
    t.svc.input_connection_reply(cu, Ok(IcReply::Bool(true)));
    t.svc.input_connection_reply(caps, Ok(IcReply::Int(0x1000)));
    let res = T::ic_results(&t.fx());
    assert_eq!(
        res,
        vec![
            (s, Ok(IcReply::SurroundingText(Some(st)))),
            (cu, Ok(IcReply::Bool(true))),
            (caps, Ok(IcReply::Int(0x1000))),
        ]
    );
}

#[test]
fn request_cursor_updates_carries_the_ime_display() {
    let mut t = opened();
    let tok = t.input_token();
    t.svc.ime_request_cursor_updates(tok, 1, None).unwrap();
    let calls = T::ic_calls(&t.fx());
    assert!(matches!(&calls[0].2, IcCall::RequestCursorUpdates { ime_display_id: 0, cursor_update_filter: None, .. }));
}

#[test]
fn unanswered_request_times_out_after_two_seconds() {
    // RemoteInputConnection.MAX_WAIT_TIME_MILLIS = 2000
    let mut t = opened();
    let tok = t.input_token();
    let r = t.svc.ime_get_text_before_cursor(tok, 1, 0).unwrap();
    t.fx();
    t.advance(IC_REQUEST_TIMEOUT_MS - 1);
    assert_eq!(t.svc.tick(), 0);
    t.advance(1);
    assert_eq!(t.svc.tick(), 1);
    assert_eq!(T::ic_results(&t.fx()), vec![(r, Err(IcFailure::TimedOut))]);
    // the late answer is dropped
    assert!(!t.svc.input_connection_reply(r, Ok(IcReply::Text(Some("late".into())))));
    assert!(t.fx().is_empty());
    assert_eq!(t.svc.tick(), 0);
}

#[test]
fn only_the_expired_requests_time_out() {
    let mut t = opened();
    let tok = t.input_token();
    let r1 = t.svc.ime_get_text_before_cursor(tok, 1, 0).unwrap();
    t.advance(1500);
    let r2 = t.svc.ime_get_text_before_cursor(tok, 1, 0).unwrap();
    t.advance(600);
    t.fx();
    assert_eq!(t.svc.tick(), 1);
    assert_eq!(T::ic_results(&t.fx()), vec![(r1, Err(IcFailure::TimedOut))]);
    assert!(t.svc.input_connection_reply(r2, Ok(IcReply::Text(None))));
}

#[test]
fn remote_failure_is_reported_as_such() {
    let mut t = opened();
    let tok = t.input_token();
    let r = t.svc.ime_get_text_before_cursor(tok, 1, 0).unwrap();
    t.fx();
    t.svc.input_connection_reply(r, Err("DeadObjectException".into()));
    assert_eq!(T::ic_results(&t.fx()), vec![(r, Err(IcFailure::Remote("DeadObjectException".into())))]);
}

#[test]
fn a_new_input_cancels_the_requests_of_the_previous_one() {
    // the old RemoteInputConnection is deactivated; its futures would never complete
    let mut t = opened();
    let tok = t.input_token();
    let r = t.svc.ime_get_text_before_cursor(tok, 1, 0).unwrap();
    t.fx();
    t.start(Start::new(1, 100).restart());
    assert_eq!(T::ic_results(&t.fx()), vec![(r, Err(IcFailure::Cancelled))]);
    assert_eq!(t.svc.ime_get_text_before_cursor(tok, 1, 0), Err(ImeError::StaleInput));
    assert!(!t.svc.input_connection_reply(r, Ok(IcReply::Text(None))));
}

#[test]
fn finish_input_ends_the_input_for_the_keyboard() {
    // IInputMethodSession.finishInput()
    let mut t = opened();
    let tok = t.input_token();
    let session = t.svc.client_session(c(1)).unwrap();
    let r = t.svc.ime_get_text_before_cursor(tok, 1, 0).unwrap();
    t.fx();
    assert!(t.svc.session_finish_input(session));
    let fx = t.fx();
    assert!(fx.iter().any(|e| matches!(e, Effect::Ime(ImeEffect::FinishInput { input_token: Some(i) }) if *i == tok)));
    assert_eq!(T::ic_results(&fx), vec![(r, Err(IcFailure::Cancelled))]);
    assert_eq!(t.svc.ime_commit_text(tok, "x", 1), Err(ImeError::StaleInput));
    assert_eq!(t.svc.cur_input_token(0), None);
    t.assert_ok();
}

#[test]
fn invalidate_input_changes_the_session_id_stamped_on_commands() {
    // IInputMethodSession.invalidateInput(editorInfo, ic, sessionId) -> header.mSessionId
    let mut t = opened();
    let tok = t.input_token();
    let session = t.svc.client_session(c(1)).unwrap();
    let r = t.svc.ime_get_text_before_cursor(tok, 1, 0).unwrap();
    t.fx();
    let mut ei = EditorInfo::for_package("app1");
    ei.initial_sel_start = 4;
    assert!(t.svc.session_invalidate_input(session, ei.clone(), ConnectionId(10), 5));
    let fx = t.fx();
    assert_eq!(T::ic_results(&fx), vec![(r, Err(IcFailure::Cancelled))], "the app would drop commands of the old id");
    assert!(fx.iter().any(|e| matches!(e, Effect::Ime(ImeEffect::InvalidateInput { session_id: 5, .. }))));
    assert_eq!(t.svc.cur_input_session_id(0), Some(5));
    t.svc.ime_commit_text(tok, "z", 1).unwrap();
    assert_eq!(T::ic_calls(&t.fx())[0].1, 5);
    // not the enabled session: ignored
    assert!(!t.svc.session_invalidate_input(SessionId(31337), ei, ConnectionId(10), 9));
}

#[test]
fn operations_on_an_unknown_input_are_stale() {
    let mut t = T::new();
    assert_eq!(t.svc.ime_commit_text(InputToken(1), "x", 1), Err(ImeError::StaleInput));
    assert!(t.fx().is_empty());
}

#[test]
fn keyboard_cannot_write_after_its_client_was_unbound() {
    let mut t = T::new();
    t.client(1);
    t.client(2);
    t.open(Start::new(1, 100));
    let old = t.input_token();
    t.open(Start::new(2, 200));
    t.fx();
    assert_eq!(t.svc.ime_commit_text(old, "to the wrong app", 1), Err(ImeError::StaleInput));
    let tok = t.input_token();
    t.svc.ime_commit_text(tok, "to the right app", 1).unwrap();
    assert_eq!(T::ic_calls(&t.fx())[0].0, ConnectionId(20));
}

// ---- app -> IME: IInputMethodSession ---------------------------------------------------------------

#[test]
fn session_calls_are_forwarded_to_the_keyboard() {
    let mut t = opened();
    let s = t.svc.client_session(c(1)).unwrap();
    assert!(t.svc.session_update_selection(s, 0, 0, 3, 3, -1, -1));
    assert!(t.svc.session_view_clicked(s, true));
    assert!(t.svc.session_update_cursor(s, Rect { left: 1, top: 2, right: 3, bottom: 4 }));
    assert!(t.svc.session_update_cursor_anchor_info(s, CursorAnchorInfo::default()));
    assert!(t.svc.session_update_extracted_text(s, 7, ExtractedText::default()));
    assert!(t.svc.session_display_completions(s, vec![]));
    assert!(t.svc.session_app_private_command(s, "act".into(), vec![]));
    assert!(t.svc.session_remove_ime_surface(s));
    let fx = t.fx();
    let names: Vec<&str> = T::imes(&fx)
        .iter()
        .map(|e| match e {
            ImeEffect::UpdateSelection { .. } => "updateSelection",
            ImeEffect::ViewClicked { .. } => "viewClicked",
            ImeEffect::UpdateCursor { .. } => "updateCursor",
            ImeEffect::UpdateCursorAnchorInfo { .. } => "updateCursorAnchorInfo",
            ImeEffect::UpdateExtractedText { .. } => "updateExtractedText",
            ImeEffect::DisplayCompletions { .. } => "displayCompletions",
            ImeEffect::AppPrivateCommand { .. } => "appPrivateCommand",
            ImeEffect::RemoveImeSurface => "removeImeSurface",
            _ => "other",
        })
        .collect();
    assert_eq!(
        names,
        vec![
            "updateSelection",
            "viewClicked",
            "updateCursor",
            "updateCursorAnchorInfo",
            "updateExtractedText",
            "displayCompletions",
            "appPrivateCommand",
            "removeImeSurface"
        ]
    );
    assert!(fx.iter().any(|e| matches!(
        e,
        Effect::Ime(ImeEffect::UpdateSelection { old_sel_start: 0, new_sel_start: 3, new_sel_end: 3, candidates_start: -1, .. })
    )));
}

#[test]
fn session_of_a_client_that_lost_the_ime_is_dropped() {
    // the IME's InputMethodSessionWrapper only accepts calls on the enabled session
    let mut t = T::new();
    t.client(1);
    t.client(2);
    t.open(Start::new(1, 100));
    let s1 = t.svc.client_session(c(1)).unwrap();
    t.open(Start::new(2, 200));
    t.fx();
    assert!(!t.svc.session_update_selection(s1, 0, 0, 1, 1, -1, -1));
    assert!(!t.svc.session_view_clicked(s1, false));
    assert!(!t.svc.session_finish_input(s1));
    assert!(t.fx().is_empty());
    let s2 = t.svc.client_session(c(2)).unwrap();
    assert!(t.svc.session_view_clicked(s2, false));
}

#[test]
fn unknown_session_is_dropped() {
    let mut t = opened();
    assert!(!t.svc.session_update_selection(SessionId(999), 0, 0, 1, 1, -1, -1));
}

#[test]
fn switching_editors_inside_one_window_retargets_the_commits() {
    // two fields of one window: each focus change is a restart with its own EditorInfo + connection
    let mut t = opened();
    let first = t.input_token();
    let mut ei = EditorInfo::for_package("app1");
    ei.input_type = 0x21;
    ei.field_id = 42;
    t.start(Start::new(1, 100).restart().connection(77).editor(ei.clone()));
    let fx = t.fx();
    let Some(Effect::Ime(ImeEffect::StartInput { connection, editor_info, restarting, input_token, .. })) =
        fx.iter().find(|e| matches!(e, Effect::Ime(ImeEffect::StartInput { .. })))
    else {
        panic!("{fx:?}")
    };
    assert_eq!(*connection, Some(ConnectionId(77)));
    assert_eq!(editor_info, &ei);
    assert!(*restarting);
    assert_ne!(*input_token, first);
    // the old field is unreachable, the new one gets the text
    assert_eq!(t.svc.ime_commit_text(first, "old", 1), Err(ImeError::StaleInput));
    t.svc.ime_commit_text(*input_token, "new", 1).unwrap();
    assert_eq!(T::ic_calls(&t.fx())[0].0, ConnectionId(77));
}

#[test]
fn focus_show_type_finish_end_to_end() {
    // the whole life of one text field: focus -> start input -> show -> keyboard window -> type -> finish -> hide
    let mut t = T::new();
    t.client(1);
    // 1. the window gains focus with a focused EditText (ALWAYS_VISIBLE) while the keyboard is cold
    let r = t.start(Start::new(1, 100).mode(soft_input::STATE_ALWAYS_VISIBLE));
    assert_eq!(r.result, ResultCode::SuccessWaitingImeBinding);
    assert_eq!(T::vis_calls(&t.fx()), vec![(1, true)], "the app is told to show the IME inset");
    // 2. the app's InsetsController asks WM; rbwm tells us; the keyboard is still starting
    assert!(!t.svc.ime_requested_changed(Some(w(100)), true, None));
    // 3. the keyboard is up: input starts, then the show is replayed
    let fx = t.connect_ime();
    assert!(idx!(fx, Effect::Ime(ImeEffect::Show { .. })).is_some());
    let ime = t.ime_token();
    // 4. the keyboard window appears: real IME inset
    t.svc.ime_window_visible(ime, 760).unwrap();
    assert_eq!(T::insets(&t.fx()), vec![(0, 760, true)]);
    // 5. the user types
    let input = t.input_token();
    t.svc.ime_set_composing_text(input, "he", 1).unwrap();
    t.svc.ime_commit_text(input, "hello ", 1).unwrap();
    let r = t.svc.ime_get_text_before_cursor(input, 6, 0).unwrap();
    let fx = t.fx();
    assert_eq!(T::ic_calls(&fx).len(), 3);
    t.svc.input_connection_reply(r, Ok(IcReply::Text(Some("hello ".into()))));
    assert_eq!(T::ic_results(&t.fx()), vec![(r, Ok(IcReply::Text(Some("hello ".into()))))]);
    // 6. the app moves focus away: finishInput, then hides the IME
    let s = t.svc.client_session(c(1)).unwrap();
    assert!(t.svc.session_finish_input(s));
    assert!(t.svc.ime_requested_changed(Some(w(100)), false, None));
    let fx = t.fx();
    assert_eq!(T::count_hide(&fx), 1);
    t.svc.ime_window_hidden(ime).unwrap();
    assert_eq!(T::insets(&t.fx()), vec![(0, 0, false)]);
    assert!(!t.svc.is_input_shown(0));
    assert_eq!(t.svc.ime_inset(0), (false, 0));
    t.assert_ok();
}
