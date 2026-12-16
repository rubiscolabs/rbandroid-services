//! `startInputOrWindowGainedFocus` and the bind/unbind life of clients and windows.
//! Reference: `InputMethodManagerService.startInputOrWindowGainedFocus*`, `startInputUncheckedLocked`,
//! `attachNewInputLocked`, `unbindCurrentClientLocked`, `onSessionCreated`.

use std::cell::RefCell;
use std::rc::Rc;

use super::harness::*;
use crate::*;

const KB: &str = "com.rubisco.keyboard/.Ime";

#[test]
fn first_start_waits_for_the_keyboard_then_binds_the_method() {
    let mut t = T::new();
    t.client(1);
    let r = t.start(Start::new(1, 100).seq(7));
    // InputBindResult for a cold IME: SUCCESS_WAITING_IME_BINDING with the IME id and the new sequence.
    assert_eq!(r.result, ResultCode::SuccessWaitingImeBinding);
    assert_eq!(r.id.as_deref(), Some(KB));
    assert_eq!(r.sequence, 1);
    assert_eq!(r.session, None);
    let fx = t.fx();
    // A16: the result comes through IInputMethodClient.onStartInputResult(res, startInputSeq).
    assert!(matches!(
        &fx[..],
        [
            Effect::ClientSetActive { active: true, fullscreen: false, .. },
            Effect::Ime(ImeEffect::Bind { method_id, display: 0, .. }),
            Effect::AddImeWindowToken { display: 0, .. },
            Effect::ClientOnStartInputResult { start_input_seq: 7, result, .. },
        ] if method_id == KB && result.result == ResultCode::SuccessWaitingImeBinding
    ), "{fx:#?}");

    // the keyboard comes up: initialize, create the session, bind input, start input, onBindMethod
    let fx = t.connect_ime();
    let i_init = idx!(fx, Effect::Ime(ImeEffect::Initialize { .. })).unwrap();
    let i_bind = idx!(fx, Effect::Ime(ImeEffect::BindInput { .. })).unwrap();
    let i_start = idx!(fx, Effect::Ime(ImeEffect::StartInput { .. })).unwrap();
    let i_done = idx!(fx, Effect::ClientOnBindMethod { .. }).unwrap();
    assert!(i_init < i_bind && i_bind < i_start && i_start < i_done, "{fx:#?}");
    let Effect::Ime(ImeEffect::StartInput { restarting, connection, editor_info, session, client_uid, .. }) = &fx[i_start] else {
        unreachable!()
    };
    assert!(!restarting);
    assert_eq!(*connection, Some(ConnectionId(10)));
    assert_eq!(editor_info.package_name, "app1");
    assert_eq!(*client_uid, uid_of(1));
    let bound = T::bind_method(&fx).unwrap();
    assert_eq!(bound.result, ResultCode::SuccessWithImeSession);
    assert_eq!(bound.session, Some(*session));
    assert_eq!(bound.id.as_deref(), Some(KB));
    assert_eq!(bound.sequence, 1);
    assert_eq!(bound.channel, None);
    assert!(t.svc.is_method_connected(0));
    t.assert_ok();
}

#[test]
fn second_start_with_a_connected_ime_and_session_answers_immediately() {
    // startInputUncheckedLocked fast path: same IME, cs.mCurSession != null -> attachNewInputLocked
    let mut t = T::new();
    t.client(1);
    t.open(Start::new(1, 100));
    t.fx();
    let first = t.input_token();
    let r = t.start(Start::new(1, 100).restart().seq(2));
    assert_eq!(r.result, ResultCode::SuccessWithImeSession);
    assert_eq!(r.sequence, 2);
    let fx = t.fx();
    // restarting = !INITIAL_CONNECTION
    assert!(matches!(
        fx.iter().find(|e| matches!(e, Effect::Ime(ImeEffect::StartInput { .. }))),
        Some(Effect::Ime(ImeEffect::StartInput { restarting: true, .. }))
    ));
    assert_eq!(T::start_result(&fx).unwrap(), r);
    assert!(T::bind_method(&fx).is_none(), "no onBindMethod when the result already has the session");
    assert_ne!(t.input_token(), first);
    // the old input is stale for the keyboard
    assert_eq!(t.svc.ime_commit_text(first, "x", 1), Err(ImeError::StaleInput));
    t.assert_ok();
}

#[test]
fn sequence_number_grows_with_every_input() {
    let mut t = T::new();
    t.client(1);
    t.open(Start::new(1, 100));
    for expected in 2..6 {
        let r = t.start(Start::new(1, 100).restart());
        assert_eq!(r.sequence, expected);
        t.fx();
    }
    assert_eq!(t.svc.cur_sequence(0), 5);
}

#[test]
fn same_window_reporting_focus_only_is_acknowledged() {
    // sameWindowFocused && isTextEditor && editorInfo == null -> SUCCESS_REPORT_WINDOW_FOCUS_ONLY
    let mut t = T::new();
    t.client(1);
    t.open(Start::new(1, 100));
    t.fx();
    let r = t.start(
        Start::new(1, 100).null_editor().flags(start_input_flags::IS_TEXT_EDITOR | start_input_flags::WINDOW_GAINED_FOCUS),
    );
    assert_eq!(r.result, ResultCode::SuccessReportWindowFocusOnly);
    assert_eq!(r.sequence, -1);
    assert_eq!(r.id, None);
    let fx = t.fx();
    assert_eq!(T::imes(&fx).len(), 0, "the IME is not touched");
}

#[test]
fn new_window_without_editor_info_is_error_null_editor_info() {
    let mut t = T::new();
    t.client(1);
    let r = t.start(Start::new(1, 100).no_editor());
    assert_eq!(r.result, ResultCode::ErrorNullEditorInfo);
    let fx = t.fx();
    assert_eq!(T::start_result(&fx).unwrap().result, ResultCode::ErrorNullEditorInfo);
    // computeState(UNSPECIFIED, focus changed, no editor, can use IME) -> hide through the client
    assert_eq!(T::vis_calls(&fx), vec![(1, false)]);
}

#[test]
fn null_window_token_is_error_null() {
    let mut t = T::new();
    t.client(1);
    let mut a = Start::new(1, 100).args();
    a.window_token = None;
    let r = t.svc.start_input_or_window_gained_focus(a).unwrap();
    assert_eq!(r.result, ResultCode::ErrorNull);
    assert_eq!(T::start_result(&t.fx()).unwrap().result, ResultCode::ErrorNull);
}

#[test]
fn unknown_client_throws_but_a_null_window_does_not() {
    let mut t = T::new();
    let mut a = Start::new(1, 100).args();
    t.focus(100);
    assert!(matches!(t.svc.start_input_or_window_gained_focus(a.clone()), Err(ImeError::IllegalArgument(_))));
    a.window_token = None;
    let r = t.svc.start_input_or_window_gained_focus(a).unwrap();
    assert_eq!(r.result, ResultCode::ErrorNull);
    assert!(t.fx().is_empty(), "no client is bound: no onStartInputResult");
}

#[test]
fn start_before_system_ready_is_error_system_not_ready() {
    let env = Rc::new(RefCell::new(EnvState::default()));
    let mut svc = ImeService::new(ImeConfig::default(), Box::new(FakeEnv(env.clone())));
    env.borrow_mut().packages.insert("app1".into(), uid_of(1));
    svc.add_client(c(1), ConnectionId(1), 0, uid_of(1), 1).unwrap();
    env.borrow_mut().focused_window = Some(w(100));
    let r = svc.start_input_or_window_gained_focus(Start::new(1, 100).args()).unwrap();
    assert_eq!(r.result, ResultCode::ErrorSystemNotReady);
    assert_eq!(r.id.as_deref(), Some(KB));
    assert!(!r.result.is_success());
}

#[test]
fn window_that_is_not_the_ime_target_is_rejected() {
    // hasInputMethodClientFocus -> NOT_IME_TARGET_WINDOW
    let mut t = T::new();
    t.client(1);
    t.focus(999);
    let r = t.svc.start_input_or_window_gained_focus(Start::new(1, 100).args()).unwrap();
    assert_eq!(r.result, ResultCode::ErrorNotImeTargetWindow);
    assert_eq!(T::start_result(&t.fx()).unwrap().result, ResultCode::ErrorNotImeTargetWindow);
    assert!(!t.svc.is_method_connected(0));
}

#[test]
fn display_mismatch_is_reported() {
    let mut t = T::new();
    t.client(1);
    t.env.borrow_mut().window_displays.insert(w(100), 3);
    let r = t.start(Start::new(1, 100));
    assert_eq!(r.result, ResultCode::ErrorDisplayIdMismatch);
}

#[test]
fn editor_of_another_package_is_rejected() {
    // InputMethodUtils.checkIfPackageBelongsToUid
    let mut t = T::new();
    t.client(1);
    let r = t.start(Start::new(1, 100).editor(EditorInfo::for_package("evil.app")));
    assert_eq!(r.result, ResultCode::ErrorInvalidPackageName);
    assert!(!t.svc.is_method_connected(0));
    let fx = t.fx();
    assert!(idx!(fx, Effect::Ime(ImeEffect::Bind { .. })).is_none());
}

#[test]
fn user_that_is_not_running_is_invalid() {
    let mut t = T::new();
    t.client(1);
    let r = t.start(Start::new(1, 100).user(10));
    assert_eq!(r.result, ResultCode::ErrorInvalidUser);
}

#[test]
fn background_user_cannot_take_the_ime() {
    // "A background user is requesting window. Hiding IME."
    let mut t = T::new();
    t.client(1);
    t.env.borrow_mut().extra_users.insert(10);
    let r = t.start(Start::new(1, 100).user(10));
    assert_eq!(r.result, ResultCode::ErrorInvalidUser);
    assert_eq!(t.svc.cur_client(10), None);
}

#[test]
fn two_clients_switch_the_ime_between_them() {
    // prepareClientSwitchLocked: unbindCurrentClient(SWITCH_CLIENT) + setActive(true) for the new one
    let mut t = T::new();
    t.client(1);
    t.client(2);
    t.open(Start::new(1, 100));
    t.fx();

    let r = t.start(Start::new(2, 200));
    // connected but no session for client 2 yet
    assert_eq!(r.result, ResultCode::SuccessWaitingImeSession);
    let fx = t.fx();
    let i_unbind_old = idx!(fx, Effect::ClientOnUnbindMethod { client: ClientId(1), reason: UnbindReason::SwitchClient, sequence: 1 }).unwrap();
    assert!(idx!(fx, Effect::ClientSetActive { client: ClientId(1), active: false, .. }).unwrap() < i_unbind_old);
    assert!(idx!(fx, Effect::Ime(ImeEffect::UnbindInput)).is_some());
    assert!(idx!(fx, Effect::ClientSetActive { client: ClientId(2), active: true, .. }).is_some());
    // onStartInputResult before onBindMethod ("MSG_BIND should arrive after MSG_START_INPUT_RESULT")
    let i_res = idx!(fx, Effect::ClientOnStartInputResult { client: ClientId(2), .. }).unwrap();
    let i_bind = idx!(fx, Effect::ClientOnBindMethod { client: ClientId(2), .. }).unwrap();
    assert!(i_res < i_bind);
    // the session of client 1 is disabled, client 2's is enabled
    let s1 = t.svc.client_session(c(1)).unwrap();
    let s2 = t.svc.client_session(c(2)).unwrap();
    assert_ne!(s1, s2);
    assert!(fx.iter().any(|e| matches!(e, Effect::Ime(ImeEffect::SetSessionEnabled { session, enabled: false }) if *session == s1)));
    assert!(fx.iter().any(|e| matches!(e, Effect::Ime(ImeEffect::SetSessionEnabled { session, enabled: true }) if *session == s2)));
    assert_eq!(t.svc.cur_client(0), Some(c(2)));
    t.assert_ok();

    // back to client 1: its session survived, the answer is immediate
    let r = t.start(Start::new(1, 100));
    assert_eq!(r.result, ResultCode::SuccessWithImeSession);
    assert_eq!(r.session, Some(s1));
    assert_eq!(r.sequence, 3);
    let fx = t.fx();
    assert!(idx!(fx, Effect::ClientOnUnbindMethod { client: ClientId(2), .. }).is_some());
    t.assert_ok();
}

#[test]
fn at_most_one_client_is_ever_active() {
    let mut t = T::new();
    for n in 1..=4 {
        t.client(n);
    }
    for round in 0..3 {
        for n in 1..=4u64 {
            t.open(Start::new(n, n * 100 + round));
            t.fx();
            assert_eq!(t.svc.cur_client(0), Some(c(n)));
            t.assert_ok();
        }
    }
}

#[test]
fn two_windows_of_one_client_keep_the_session() {
    let mut t = T::new();
    t.client(1);
    t.open(Start::new(1, 100));
    t.fx();
    let r = t.start(Start::new(1, 101));
    assert_eq!(r.result, ResultCode::SuccessWithImeSession);
    let fx = t.fx();
    assert!(idx!(fx, Effect::ClientOnUnbindMethod { .. }).is_none(), "same client: no unbind");
    assert_eq!(t.svc.focused_window(0), Some(w(101)));
}

#[test]
fn window_losing_focus_hides_the_ime_and_unbinds_the_client() {
    // Rubisco extension: the equivalent of Android relying on the next focus owner's startInput.
    let mut t = T::new();
    t.client(1);
    t.open(Start::new(1, 100));
    assert!(t.svc.ime_requested_changed(Some(w(100)), true, None));
    t.fx();
    let old = t.input_token();

    t.svc.window_focus_lost(w(100));
    let fx = t.fx();
    assert_eq!(T::count_hide(&fx), 1);
    assert_eq!(T::vis_calls(&fx), vec![(1, false)]);
    assert!(idx!(fx, Effect::Ime(ImeEffect::UnbindInput)).is_some());
    assert!(idx!(fx, Effect::ClientOnUnbindMethod { reason: UnbindReason::Unspecified, .. }).is_some());
    assert_eq!(t.svc.cur_client(0), None);
    assert_eq!(t.svc.focused_window(0), None);
    assert!(!t.svc.is_input_shown(0));
    assert_eq!(t.svc.ime_commit_text(old, "late", 1), Err(ImeError::StaleInput));
    t.assert_ok();

    // the window comes back: a normal fresh start (the IME is still connected, the session is kept)
    let r = t.start(Start::new(1, 100));
    assert_eq!(r.result, ResultCode::SuccessWithImeSession);
}

#[test]
fn focus_loss_of_a_window_that_is_no_longer_the_focus_window_is_ignored() {
    // the new window's startInput usually arrives first
    let mut t = T::new();
    t.client(1);
    t.client(2);
    t.open(Start::new(1, 100));
    t.open(Start::new(2, 200));
    t.fx();
    t.svc.window_focus_lost(w(100));
    assert!(t.fx().is_empty());
    assert_eq!(t.svc.cur_client(0), Some(c(2)));
}

#[test]
fn window_removed_forgets_the_requested_visibility() {
    let mut t = T::new();
    t.client(1);
    t.open(Start::new(1, 100));
    t.svc.ime_requested_changed(Some(w(100)), true, None);
    assert!(t.svc.is_requested_ime_visible(0, w(100)));
    t.svc.window_removed(w(100));
    assert!(!t.svc.is_requested_ime_visible(0, w(100)));
    assert_eq!(t.svc.focused_window(0), None);
    t.assert_ok();
}

#[test]
fn ime_disabled_for_the_display_policy_gives_no_ime() {
    // startInputUncheckedLocked: ImeHiddenByDisplayPolicy -> HIDE_DISPLAY_IME_POLICY_HIDE, NO_IME
    let mut t = T::new();
    t.svc.add_client(c(5), ConnectionId(55), 3, uid_of(5), 5).unwrap();
    t.env.borrow_mut().packages.insert("app5".into(), uid_of(5));
    t.env.borrow_mut().window_displays.insert(w(500), 3);
    t.env.borrow_mut().policies.insert(3, DisplayImePolicy::Hide);
    let r = t.start(Start::new(5, 500));
    assert_eq!(r.result, ResultCode::ErrorNoIme);
    let fx = t.fx();
    assert!(idx!(fx, Effect::Ime(ImeEffect::Bind { .. })).is_none());
}

#[test]
fn display_policy_fallback_shows_the_ime_on_the_default_display() {
    let mut t = T::new();
    t.svc.add_client(c(5), ConnectionId(55), 3, uid_of(5), 5).unwrap();
    t.env.borrow_mut().packages.insert("app5".into(), uid_of(5));
    t.env.borrow_mut().window_displays.insert(w(500), 3);
    t.env.borrow_mut().policies.insert(3, DisplayImePolicy::FallbackDisplay);
    t.start(Start::new(5, 500));
    let fx = t.fx();
    assert!(idx!(fx, Effect::Ime(ImeEffect::Bind { display: 0, .. })).is_some(), "{fx:#?}");
}

#[test]
fn local_display_policy_binds_the_ime_to_that_display() {
    let mut t = T::new();
    t.svc.add_client(c(5), ConnectionId(55), 3, uid_of(5), 5).unwrap();
    t.env.borrow_mut().packages.insert("app5".into(), uid_of(5));
    t.env.borrow_mut().window_displays.insert(w(500), 3);
    t.start(Start::new(5, 500));
    let fx = t.fx();
    assert!(idx!(fx, Effect::Ime(ImeEffect::Bind { display: 3, .. })).is_some());
}

#[test]
fn prevent_ime_startup_for_windows_without_a_text_editor() {
    // shouldPreventImeStartupLocked (config_preventImeStartupUnlessTextEditor)
    let mut cfg = ImeConfig::default();
    cfg.prevent_ime_startup_unless_text_editor = true;
    let mut t = T::with(cfg);
    t.client(1);
    let r = t.start(Start::new(1, 100).flags(start_input_flags::WINDOW_GAINED_FOCUS));
    assert_eq!(r.result, ResultCode::ErrorNoEditor);
    let fx = t.fx();
    assert!(idx!(fx, Effect::Ime(ImeEffect::Bind { .. })).is_none());
    // a text editor starts the IME
    let r = t.start(Start::new(1, 101));
    assert_eq!(r.result, ResultCode::SuccessWaitingImeBinding);
}

#[test]
fn non_preemptible_ime_may_start_anyway() {
    let mut cfg = ImeConfig::default();
    cfg.prevent_ime_startup_unless_text_editor = true;
    cfg.non_preemptible_methods = vec!["com.rubisco.keyboard".into()];
    let mut t = T::with(cfg);
    t.client(1);
    let r = t.start(Start::new(1, 100).flags(start_input_flags::WINDOW_GAINED_FOCUS));
    assert_eq!(r.result, ResultCode::SuccessWaitingImeBinding);
}

#[test]
fn old_apps_may_show_the_ime_without_a_text_editor_flag() {
    // isSoftInputModeStateVisibleAllowed: targetSdk < P is always allowed
    let mode = soft_input::STATE_VISIBLE | soft_input::IS_FORWARD_NAVIGATION;
    let mut t = T::new();
    t.client(1);
    t.start(Start::new(1, 100).mode(mode).flags(start_input_flags::WINDOW_GAINED_FOCUS).sdk(27));
    assert_eq!(T::vis_calls(&t.fx()), vec![(1, true)]);

    let mut t = T::new();
    t.client(1);
    t.start(Start::new(1, 100).mode(mode).flags(start_input_flags::WINDOW_GAINED_FOCUS).sdk(34));
    assert!(T::vis_calls(&t.fx()).is_empty(), "P+ needs a focused text editor for STATE_VISIBLE");
}

#[test]
fn soft_input_mode_visible_allowed_table() {
    use start_input_flags::*;
    assert!(is_soft_input_mode_state_visible_allowed(27, 0));
    assert!(!is_soft_input_mode_state_visible_allowed(28, 0));
    assert!(!is_soft_input_mode_state_visible_allowed(34, VIEW_HAS_FOCUS));
    assert!(!is_soft_input_mode_state_visible_allowed(34, IS_TEXT_EDITOR));
    assert!(is_soft_input_mode_state_visible_allowed(34, VIEW_HAS_FOCUS | IS_TEXT_EDITOR));
}

#[test]
fn bind_result_carries_the_spell_checker_suppression_of_the_ime() {
    let mut cfg = ImeConfig::default();
    cfg.methods[0].suppresses_spell_checker = true;
    let mut t = T::with(cfg);
    t.client(1);
    t.open(Start::new(1, 100));
    let b = T::bind_method(&t.log).unwrap();
    assert!(b.is_input_method_suppressing_spell_checker);
}

#[test]
fn input_connection_and_back_callback_are_forwarded_to_the_keyboard() {
    let mut t = T::new();
    t.client(1);
    let mut a = Start::new(1, 100).connection(4242).args();
    a.ime_back_callback = Some(77);
    t.focus(100);
    t.svc.start_input_or_window_gained_focus(a).unwrap();
    t.fx();
    let fx = t.connect_ime();
    let Some(Effect::Ime(ImeEffect::StartInput { connection, ime_back_callback, display, .. })) =
        fx.iter().find(|e| matches!(e, Effect::Ime(ImeEffect::StartInput { .. })))
    else {
        panic!("{fx:?}")
    };
    assert_eq!(*connection, Some(ConnectionId(4242)));
    assert_eq!(*ime_back_callback, Some(77));
    assert_eq!(*display, 0);
}

#[test]
fn input_without_connection_has_no_commit_target() {
    // inputConnection == null: the editor exists but cannot be written to
    let mut t = T::new();
    t.client(1);
    t.open(Start::new(1, 100).connection(0));
    let mut a = Start::new(1, 100).restart().args();
    a.input_connection = None;
    t.focus(100);
    t.svc.start_input_or_window_gained_focus(a).unwrap();
    t.fx();
    let tok = t.input_token();
    assert_eq!(t.svc.ime_commit_text(tok, "x", 1), Err(ImeError::NoActiveInput));
}

#[test]
fn optimize_flag_off_reports_the_target_window_when_the_ime_confirms() {
    // reportStartInputLocked path (optimize_ime_input_target_update disabled)
    let mut cfg = ImeConfig::default();
    cfg.optimize_ime_input_target_update = false;
    let mut t = T::with(cfg);
    t.client(1);
    t.open(Start::new(1, 100));
    assert!(idx!(t.log, Effect::UpdateImeTargetWindow { .. }).is_none());
    let tok = t.input_token();
    let ime = t.ime_token();
    t.svc.ime_report_start_input(ime, tok).unwrap();
    let fx = t.fx();
    assert!(idx!(fx, Effect::UpdateImeTargetWindow { window: WindowToken(100) }).is_some());
}

#[test]
fn optimize_flag_on_reports_the_target_window_at_attach() {
    let mut t = T::new();
    t.client(1);
    t.open(Start::new(1, 100));
    assert!(idx!(t.log, Effect::UpdateImeTargetWindow { window: WindowToken(100) }).is_some());
}
