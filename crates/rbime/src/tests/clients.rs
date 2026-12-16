//! Client registration (`ClientController`) and client death (`onClientRemoved`).

use super::harness::*;
use crate::*;

#[test]
fn add_client_twice_for_same_uid_pid_display_is_a_security_exception() {
    // ClientController.addClient: "uid=.../pid=.../displayId=... is already registered"
    let mut t = T::new();
    t.client(1);
    let e = t.svc.add_client(c(99), ConnectionId(5), 0, uid_of(1), 1).unwrap_err();
    assert!(matches!(e, ImeError::Security(_)), "{e:?}");
    assert!(!t.svc.has_client(c(99)));
}

#[test]
fn same_process_on_another_display_is_a_separate_client() {
    let mut t = T::new();
    t.client(1);
    t.svc.add_client(c(99), ConnectionId(5), 2, uid_of(1), 1).unwrap();
    assert!(t.svc.has_client(c(99)));
}

#[test]
fn registering_the_same_binder_twice_is_an_illegal_state() {
    let mut t = T::new();
    t.client(1);
    let e = t.svc.add_client(c(1), ConnectionId(5), 0, 5, 5).unwrap_err();
    assert!(matches!(e, ImeError::IllegalState(_)));
}

#[test]
fn removing_an_unknown_client_is_a_no_op() {
    let mut t = T::new();
    assert!(!t.svc.remove_client(c(7)));
    assert!(t.fx().is_empty());
}

#[test]
fn removed_client_can_no_longer_start_input() {
    // startInputOrWindowGainedFocus -> IllegalArgumentException("Unknown client")
    let mut t = T::new();
    t.client(1);
    assert!(t.svc.remove_client(c(1)));
    t.focus(100);
    let e = t.svc.start_input_or_window_gained_focus(Start::new(1, 100).args()).unwrap_err();
    assert!(matches!(e, ImeError::IllegalArgument(_)));
    assert!(t.fx().is_empty());
}

#[test]
fn client_removed_after_the_uid_pid_slot_is_free_again() {
    let mut t = T::new();
    t.client(1);
    t.svc.remove_client(c(1));
    t.svc.add_client(c(50), ConnectionId(9), 0, uid_of(1), 1).unwrap();
}

#[test]
fn removing_the_current_client_hides_the_ime_and_unbinds_input() {
    // onClientRemovedInternalLocked: hideCurrentInputLocked(HIDE_REMOVE_CLIENT); unbindInput; mCurClient = null
    let mut t = T::new();
    t.client(1);
    t.open(Start::new(1, 100));
    assert!(t.svc.ime_requested_changed(Some(w(100)), true, None));
    t.fx();
    assert!(t.svc.is_input_shown(0));

    assert!(t.svc.remove_client(c(1)));
    let fx = t.fx();
    assert!(matches!(
        fx.iter().find(|e| matches!(e, Effect::Ime(ImeEffect::Hide { .. }))),
        Some(Effect::Ime(ImeEffect::Hide { reason: ShowHideReason::HideRemoveClient, .. }))
    ));
    assert!(idx!(fx, Effect::Ime(ImeEffect::UnbindInput)).is_some());
    assert!(idx!(fx, Effect::Ime(ImeEffect::FinishSession { .. })).is_some());
    assert_eq!(t.svc.cur_client(0), None);
    assert_eq!(t.svc.focused_window_client(0), None);
    assert!(!t.svc.is_input_shown(0));
    t.assert_ok();
}

#[test]
fn removing_a_client_that_is_not_current_leaves_the_ime_alone() {
    let mut t = T::new();
    t.client(1);
    t.client(2);
    t.open(Start::new(1, 100));
    t.fx();
    assert!(t.svc.remove_client(c(2)));
    let fx = t.fx();
    assert!(fx.is_empty(), "{fx:?}");
    assert_eq!(t.svc.cur_client(0), Some(c(1)));
}

#[test]
fn removing_the_focused_window_client_without_input_clears_the_focus_state() {
    // Deliberately more thorough than Android: a dead client is never kept as focus owner.
    let mut t = T::new();
    t.client(1);
    // a window gained focus but has no editor: the client is the focused one, never current
    t.open(Start::new(1, 100).no_editor());
    assert_eq!(t.svc.focused_window_client(0), Some(c(1)));
    assert_eq!(t.svc.cur_client(0), None);
    t.svc.remove_client(c(1));
    assert_eq!(t.svc.focused_window_client(0), None);
    t.assert_ok();
}

#[test]
fn removing_the_current_client_cancels_its_pending_requests() {
    let mut t = T::new();
    t.client(1);
    t.open(Start::new(1, 100));
    t.fx();
    let tok = t.input_token();
    let r = t.svc.ime_get_text_before_cursor(tok, 10, 0).unwrap();
    t.fx();
    t.svc.remove_client(c(1));
    let fx = t.fx();
    let res = T::ic_results(&fx);
    assert_eq!(res, vec![(r, Err(IcFailure::Cancelled))]);
    assert_eq!(t.svc.pending_request_count(), 0);
}

#[test]
fn client_death_releases_the_session_for_good() {
    let mut t = T::new();
    t.client(1);
    t.open(Start::new(1, 100));
    let s = t.svc.client_session(c(1)).unwrap();
    t.fx();
    t.svc.remove_client(c(1));
    let fx = t.fx();
    assert!(fx.iter().any(|e| matches!(e, Effect::Ime(ImeEffect::FinishSession { session }) if *session == s)));
    // a new client gets a different session
    t.client(2);
    t.open(Start::new(2, 200));
    assert_ne!(t.svc.client_session(c(2)), Some(s));
}
