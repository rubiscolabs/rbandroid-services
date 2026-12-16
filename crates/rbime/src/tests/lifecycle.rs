//! Keyboard lifecycle: crash and rebind, switching IME, binding races, user switch.
//! Reference: `InputMethodBindingController` (`onServiceConnected/Disconnected`, `bindCurrentMethod`,
//! `unbindCurrentMethod`, `setCurrentMethodVisible`), `setInputMethodLocked`, `tryReuseConnectionLocked`.

use super::harness::*;
use crate::*;

const KB: &str = "com.rubisco.keyboard/.Ime";
const OTHER: &str = "com.example.ime/.Ime";

fn two_imes() -> ImeConfig {
    let mut cfg = ImeConfig::default();
    cfg.methods.push(InputMethodInfo::new("com.example.ime", ".Ime"));
    cfg
}

/// Client 1, window 100, keyboard up and shown at 700 px.
fn shown() -> T {
    let mut t = T::new();
    t.client(1);
    t.open(Start::new(1, 100));
    t.svc.ime_requested_changed(Some(w(100)), true, None);
    let ime = t.ime_token();
    t.svc.ime_window_visible(ime, 700).unwrap();
    t.fx();
    t
}

#[test]
fn keyboard_crash_unbinds_the_client_and_removes_the_inset() {
    // onServiceDisconnected: clearCurMethodAndSessions + unbindCurrentClientLocked(DISCONNECT_IME)
    let mut t = shown();
    let ime = t.ime_token();
    assert_eq!(t.svc.ime_inset(0), (true, 700));
    assert!(t.svc.ime_disconnected(ime));
    let fx = t.fx();
    assert_eq!(T::insets(&fx), vec![(0, 0, false)]);
    assert!(idx!(fx, Effect::ClientSetActive { active: false, .. }).is_some());
    assert!(fx.iter().any(|e| matches!(e, Effect::ClientOnUnbindMethod { reason: UnbindReason::DisconnectIme, sequence: 1, .. })));
    assert!(fx.iter().any(|e| matches!(e, Effect::ImeWindowStatus { vis: 0, .. })));
    // the keyboard process is gone: nothing to tell it
    assert!(idx!(fx, Effect::Ime(ImeEffect::UnbindInput)).is_none());
    assert!(idx!(fx, Effect::Ime(ImeEffect::Hide { .. })).is_none());
    assert!(!t.svc.is_method_connected(0));
    assert!(!t.svc.is_input_shown(0));
    assert_eq!(t.svc.cur_client(0), None);
    assert_eq!(t.svc.client_session(c(1)), None, "sessions die with the keyboard");
    t.assert_ok();
}

#[test]
fn keyboard_crash_then_quick_restart_resumes_input_and_reshows() {
    // The app restarts input on onUnbindMethod(DISCONNECT_IME); within TIME_TO_RECONNECT it waits for the
    // restarted keyboard (SUCCESS_WAITING_IME_BINDING), then onServiceConnected re-creates the session.
    let mut t = shown();
    let ime = t.ime_token();
    t.svc.ime_disconnected(ime);
    t.fx();
    t.advance(500);
    let r = t.start(Start::new(1, 100).restart().seq(9));
    assert_eq!(r.result, ResultCode::SuccessWaitingImeBinding);
    assert_eq!(r.id.as_deref(), Some(KB));
    let fx = t.fx();
    assert!(idx!(fx, Effect::Ime(ImeEffect::Bind { .. })).is_none(), "the binding is still there, no new Bind");
    assert_eq!(T::start_result(&fx).unwrap().result, ResultCode::SuccessWaitingImeBinding);

    // the shell restarted its keyboard: same binding token
    assert!(t.svc.ime_connected(ime));
    let fx = t.fx();
    assert!(idx!(fx, Effect::Ime(ImeEffect::Initialize { .. })).is_some());
    assert!(idx!(fx, Effect::Ime(ImeEffect::StartInput { .. })).is_some());
    // the window still wants the IME: shown again, after the input is started
    assert!(idx!(fx, Effect::Ime(ImeEffect::Show { .. })).unwrap() > idx!(fx, Effect::Ime(ImeEffect::StartInput { .. })).unwrap());
    assert_eq!(T::bind_method(&fx).unwrap().result, ResultCode::SuccessWithImeSession);
    assert!(t.svc.is_input_shown(0));
    // the keyboard reports its new window: the inset is back
    t.svc.ime_window_visible(ime, 700).unwrap();
    assert_eq!(T::insets(&t.fx()), vec![(0, 700, true)]);
    t.assert_ok();
}

#[test]
fn keyboard_that_stays_dead_for_three_seconds_is_rebound() {
    // tryReuseConnectionLocked: bindingDuration >= TIME_TO_RECONNECT -> disconnect/reconnect
    let mut t = shown();
    let old = t.ime_token();
    t.svc.ime_disconnected(old);
    t.fx();
    t.advance(TIME_TO_RECONNECT_MS);
    let r = t.start(Start::new(1, 100).restart());
    assert_eq!(r.result, ResultCode::SuccessWaitingImeBinding);
    let fx = t.fx();
    let new = t.last_bind_token().unwrap();
    assert_ne!(new, old);
    assert!(fx.iter().any(|e| matches!(e, Effect::Ime(ImeEffect::Unbind { token }) if *token == old)));
    assert!(fx.iter().any(|e| matches!(e, Effect::RemoveImeWindowToken { token, .. } if *token == old)));
    assert!(fx.iter().any(|e| matches!(e, Effect::AddImeWindowToken { token, .. } if *token == new)));
    // the old keyboard instance cannot connect any more
    assert!(!t.svc.ime_connected(old));
    assert!(t.svc.ime_connected(new));
    t.assert_ok();
}

#[test]
fn just_before_three_seconds_it_still_waits() {
    let mut t = shown();
    let ime = t.ime_token();
    t.svc.ime_disconnected(ime);
    t.fx();
    t.advance(TIME_TO_RECONNECT_MS - 1);
    t.start(Start::new(1, 100).restart());
    let fx = t.fx();
    assert!(idx!(fx, Effect::Ime(ImeEffect::Bind { .. })).is_none());
}

#[test]
fn show_request_with_a_dead_keyboard_for_three_seconds_forces_a_reconnect() {
    // setCurrentMethodVisible: "Force disconnect/connect to the IME" (same token)
    let mut t = T::new();
    t.client(1);
    t.start(Start::new(1, 100));
    t.fx();
    let tok = t.last_bind_token().unwrap();
    t.advance(TIME_TO_RECONNECT_MS + 1);
    assert!(!t.svc.ime_requested_changed(Some(w(100)), true, None));
    let fx = t.fx();
    let i_un = idx!(fx, Effect::Ime(ImeEffect::Unbind { .. })).unwrap();
    let i_bind = idx!(fx, Effect::Ime(ImeEffect::Bind { .. })).unwrap();
    assert!(i_un < i_bind);
    assert!(matches!(&fx[i_bind], Effect::Ime(ImeEffect::Bind { token, .. }) if *token == tok));
}

#[test]
fn show_request_without_any_binding_binds_the_keyboard() {
    // setCurrentMethodVisible: "No IME is currently connected" and no main connection -> bindCurrentMethod
    let mut t = shown();
    let ime = t.ime_token();
    t.svc.ime_binding_died(ime);
    t.fx();
    // client still current (binding died, the client was not unbound), asks to show again
    assert_eq!(t.svc.cur_client(0), Some(c(1)));
    assert!(!t.svc.ime_requested_changed(Some(w(100)), true, None));
    let fx = t.fx();
    assert!(idx!(fx, Effect::Ime(ImeEffect::Bind { .. })).is_some());
}

#[test]
fn stale_or_unknown_connect_is_ignored() {
    let mut t = T::new();
    assert!(!t.svc.ime_connected(ImeToken(12345)));
    assert!(!t.svc.ime_disconnected(ImeToken(12345)));
    assert!(!t.svc.ime_binding_died(ImeToken(12345)));
    assert!(t.fx().is_empty());
}

#[test]
fn disconnect_of_a_keyboard_that_was_never_connected_is_ignored() {
    let mut t = T::new();
    t.client(1);
    t.start(Start::new(1, 100));
    t.fx();
    let tok = t.last_bind_token().unwrap();
    assert!(!t.svc.ime_disconnected(tok));
}

#[test]
fn connecting_twice_creates_a_fresh_session() {
    // onServiceConnected -> reRequestCurrentClientSessionLocked
    let mut t = T::new();
    t.client(1);
    t.open(Start::new(1, 100));
    t.fx();
    let first = t.svc.client_session(c(1)).unwrap();
    let ime = t.ime_token();
    assert!(t.svc.ime_connected(ime));
    let fx = t.fx();
    let second = t.svc.client_session(c(1)).unwrap();
    assert_ne!(first, second);
    assert!(fx.iter().any(|e| matches!(e, Effect::Ime(ImeEffect::FinishSession { session }) if *session == first)));
    assert!(idx!(fx, Effect::ClientOnBindMethod { .. }).is_some());
    t.assert_ok();
}

#[test]
fn binding_died_drops_the_binding_but_keeps_the_client() {
    // onBindingDied -> unbindCurrentMethod
    let mut t = shown();
    let ime = t.ime_token();
    assert!(t.svc.ime_binding_died(ime));
    let fx = t.fx();
    assert!(idx!(fx, Effect::Ime(ImeEffect::Unbind { .. })).is_some());
    assert!(idx!(fx, Effect::RemoveImeWindowToken { .. }).is_some());
    assert_eq!(T::insets(&fx), vec![(0, 0, false)]);
    assert!(idx!(fx, Effect::ClientOnUnbindMethod { .. }).is_none());
    assert_eq!(t.svc.cur_ime_token(0), None);
    // next input binds again, with a new token
    let r = t.start(Start::new(1, 100).restart());
    assert_eq!(r.result, ResultCode::SuccessWaitingImeBinding);
    t.fx();
    let new = t.last_bind_token().unwrap();
    assert_ne!(new, ime);
    t.assert_ok();
}

#[test]
fn window_loses_focus_while_the_keyboard_is_still_starting() {
    let mut t = T::new();
    t.client(1);
    t.start(Start::new(1, 100));
    t.fx();
    t.svc.window_focus_lost(w(100));
    t.fx();
    let fx = t.connect_ime();
    assert!(idx!(fx, Effect::Ime(ImeEffect::StartInput { .. })).is_none(), "nobody to start input for");
    assert!(idx!(fx, Effect::ClientOnBindMethod { .. }).is_none());
    t.assert_ok();
}

#[test]
fn client_dies_while_the_keyboard_is_starting() {
    let mut t = T::new();
    t.client(1);
    t.start(Start::new(1, 100));
    t.svc.remove_client(c(1));
    t.fx();
    let fx = t.connect_ime();
    assert!(idx!(fx, Effect::ClientOnBindMethod { .. }).is_none());
    assert!(idx!(fx, Effect::Ime(ImeEffect::StartInput { .. })).is_none());
    t.assert_ok();
}

#[test]
fn second_client_takes_over_while_the_keyboard_is_starting() {
    // tryReuseConnectionLocked: connected to the service but no interface yet -> wait
    let mut t = T::new();
    t.client(1);
    t.client(2);
    t.start(Start::new(1, 100));
    t.fx();
    let r = t.start(Start::new(2, 200));
    assert_eq!(r.result, ResultCode::SuccessWaitingImeBinding);
    let fx = t.fx();
    assert!(idx!(fx, Effect::ClientOnUnbindMethod { client: ClientId(1), .. }).is_some());
    assert!(idx!(fx, Effect::Ime(ImeEffect::Bind { .. })).is_none(), "no second Bind");
    let fx = t.connect_ime();
    let binds: Vec<_> = fx.iter().filter(|e| matches!(e, Effect::ClientOnBindMethod { .. })).collect();
    assert_eq!(binds.len(), 1);
    assert!(matches!(binds[0], Effect::ClientOnBindMethod { client: ClientId(2), .. }));
    assert_eq!(t.svc.client_session(c(1)), None);
    t.assert_ok();
}

// ---- switching IME -------------------------------------------------------------------------------

#[test]
fn switching_ime_unbinds_everything_and_rebinds_the_new_one() {
    // setInputMethodLocked (different IME): unbindCurrentMethod + unbindCurrentClient(SWITCH_IME)
    let mut t = T::with(two_imes());
    t.client(1);
    t.open(Start::new(1, 100));
    t.svc.ime_requested_changed(Some(w(100)), true, None);
    let ime = t.ime_token();
    t.svc.ime_window_visible(ime, 700).unwrap();
    t.fx();

    t.svc.set_input_method(0, OTHER, None).unwrap();
    let fx = t.fx();
    assert!(fx.iter().any(|e| matches!(e, Effect::InputMethodChanged { id } if id == OTHER)));
    assert!(fx.iter().any(|e| matches!(e, Effect::Ime(ImeEffect::Unbind { token }) if *token == ime)));
    assert!(fx.iter().any(|e| matches!(e, Effect::ClientOnUnbindMethod { reason: UnbindReason::SwitchIme, .. })));
    assert_eq!(T::insets(&fx), vec![(0, 0, false)]);
    assert_eq!(t.svc.selected_input_method_id(0).as_deref(), Some(OTHER));
    assert!(!t.svc.is_input_shown(0));

    // the app restarts input: the new IME is bound and, the window still wanting the IME, shown
    let r = t.start(Start::new(1, 100).restart());
    assert_eq!(r.result, ResultCode::SuccessWaitingImeBinding);
    assert_eq!(r.id.as_deref(), Some(OTHER));
    let fx = t.fx();
    assert!(fx.iter().any(|e| matches!(e, Effect::Ime(ImeEffect::Bind { method_id, .. }) if method_id == OTHER)));
    let fx = t.connect_ime();
    assert!(idx!(fx, Effect::Ime(ImeEffect::Show { .. })).is_some());
    assert!(T::bind_method(&fx).unwrap().id.as_deref() == Some(OTHER));
    t.assert_ok();
}

#[test]
fn switching_to_the_ime_that_is_already_selected_is_only_a_subtype_change() {
    let mut cfg = ImeConfig::default();
    cfg.methods[0].subtypes.push(InputMethodSubtype::keyboard("fr_FR"));
    let fr = cfg.methods[0].subtypes[1].clone();
    let mut t = T::with(cfg);
    t.client(1);
    t.open(Start::new(1, 100));
    t.fx();
    t.svc.set_input_method(0, KB, Some(&fr)).unwrap();
    let fx = t.fx();
    assert!(fx.iter().any(|e| matches!(e, Effect::Ime(ImeEffect::ChangeInputMethodSubtype { subtype: Some(s) }) if s == &fr)));
    assert!(idx!(fx, Effect::ClientOnUnbindMethod { .. }).is_none());
    assert_eq!(t.svc.get_current_input_method_subtype(0), Some(fr));
}

#[test]
fn keyboard_can_switch_the_ime_with_its_token() {
    let mut t = T::with(two_imes());
    t.client(1);
    t.open(Start::new(1, 100));
    t.fx();
    let ime = t.ime_token();
    assert_eq!(t.svc.ime_set_input_method(ImeToken(9999), OTHER, None), Err(ImeError::InvalidImeToken));
    t.svc.ime_set_input_method(ime, OTHER, None).unwrap();
    assert_eq!(t.svc.selected_input_method_id(0).as_deref(), Some(OTHER));
}

#[test]
fn unknown_ime_id_is_an_illegal_argument() {
    let mut t = T::new();
    assert!(matches!(t.svc.set_input_method(0, "no.such/.Ime", None), Err(ImeError::IllegalArgument(_))));
}

#[test]
fn a_disabled_ime_cannot_be_selected() {
    // setInputMethodWithSubtypeIndexLocked: "Requested IME is not enabled"
    let mut t = T::with(two_imes());
    assert!(t.svc.set_input_method_enabled(OTHER, false, 0));
    t.client(1);
    t.open(Start::new(1, 100));
    let ime = t.ime_token();
    let e = t.svc.ime_set_input_method(ime, OTHER, None);
    assert!(matches!(e, Err(ImeError::IllegalState(_))));
    assert!(!t.svc.switch_to_input_method(OTHER, -1, 0));
    assert!(t.svc.set_input_method_enabled(OTHER, true, 0));
    assert!(t.svc.switch_to_input_method(OTHER, -1, 0));
}

#[test]
fn disabling_the_selected_ime_selects_another() {
    let mut t = T::with(two_imes());
    assert!(t.svc.set_input_method_enabled(KB, false, 0));
    assert_eq!(t.svc.selected_input_method_id(0).as_deref(), Some(OTHER));
    assert!(!t.svc.set_input_method_enabled(KB, false, 0), "already disabled");
}

#[test]
fn disabling_the_only_ime_leaves_no_ime() {
    let mut t = T::new();
    t.client(1);
    t.open(Start::new(1, 100));
    t.fx();
    assert!(t.svc.set_input_method_enabled(KB, false, 0));
    assert_eq!(t.svc.selected_input_method_id(0), None);
    let fx = t.fx();
    assert!(fx.iter().any(|e| matches!(e, Effect::ClientOnUnbindMethod { reason: UnbindReason::NoIme, .. })));
    let r = t.start(Start::new(1, 100).restart());
    assert_eq!(r.result, ResultCode::ErrorNoIme);
}

// ---- users, screen ---------------------------------------------------------------------------------

#[test]
fn user_switch_unbinds_and_asks_clients_to_start_again() {
    // switchUserOnHandlerLocked
    let mut t = T::new();
    t.client(1);
    t.open(Start::new(1, 100));
    t.env.borrow_mut().extra_users.insert(10);
    t.fx();
    t.svc.switch_user(10);
    let fx = t.fx();
    assert!(fx.iter().any(|e| matches!(e, Effect::ClientOnUnbindMethod { reason: UnbindReason::SwitchUser, .. })));
    assert!(idx!(fx, Effect::ClientScheduleStartInputIfNecessary { client: ClientId(1), .. }).is_some());
    assert_eq!(t.svc.current_ime_user(), 10);
    // user 0 is now a background user
    t.focus(100);
    let r = t.svc.start_input_or_window_gained_focus(Start::new(1, 100).args()).unwrap();
    assert_eq!(r.result, ResultCode::ErrorInvalidUser);
    t.assert_ok();
}

#[test]
fn every_show_is_matched_by_a_hide_or_the_death_of_the_keyboard_or_client() {
    // property: after any ending, nothing is left shown
    for ending in 0..4 {
        let mut t = shown();
        match ending {
            0 => {
                t.svc.ime_requested_changed(Some(w(100)), false, None);
            }
            1 => {
                t.svc.remove_client(c(1));
            }
            2 => {
                let i = t.ime_token();
                t.svc.ime_disconnected(i);
            }
            _ => {
                t.svc.window_focus_lost(w(100));
            }
        }
        assert!(!t.svc.is_input_shown(0), "ending {ending}");
        if ending == 2 {
            // the keyboard window died with its process: no lingering inset (the others wait for the
            // shell to report that its window is gone)
            assert!(!t.svc.ime_inset(0).0, "ending {ending}: the inset must not linger");
        }
        t.assert_ok();
    }
}

#[test]
fn ime_binding_state_is_per_user_and_unknown_users_are_empty() {
    let mut t = T::new();
    assert_eq!(t.svc.cur_client(7), None);
    assert!(t.svc.get_input_method_list(7, 0).is_empty());
    assert!(t.svc.get_enabled_input_method_list(7).is_empty());
}
