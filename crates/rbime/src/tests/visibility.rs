//! Show / hide: explicit requests, IME window status, the IME inset, accessibility policy.
//! Reference: `showCurrentInputLocked`, `hideCurrentInputLocked`, `performShow/HideIme`,
//! `setImeWindowStatusLocked`, `updateSystemUiLocked`, `reportPerceptible`.

use super::harness::*;
use crate::*;

fn two_imes() -> ImeConfig {
    let mut cfg = ImeConfig::default();
    cfg.methods.push(InputMethodInfo::new("com.example.ime", ".Ime"));
    cfg
}

fn opened() -> T {
    let mut t = T::new();
    t.client(1);
    t.open(Start::new(1, 100));
    t.fx();
    t
}

#[test]
fn app_requested_show_reaches_the_keyboard() {
    // WM requested-visible listener -> showCurrentInputInternal -> performShowIme
    let mut t = opened();
    assert!(t.svc.ime_requested_changed(Some(w(100)), true, None));
    let fx = t.fx();
    assert!(matches!(
        &fx[..],
        [
            Effect::Ime(ImeEffect::Show { reason: ShowHideReason::ShowSoftInput, .. }),
            Effect::ImeToggleRequested { show: true, focused_window: Some(WindowToken(100)), request_window: Some(WindowToken(100)), display: 0 },
        ]
    ), "{fx:#?}");
    assert!(t.svc.is_input_shown(0));
    assert!(t.svc.is_requested_ime_visible(0, w(100)));
    t.assert_ok();
}

#[test]
fn show_wrapper_names_match_the_pre_a16_api() {
    let mut t = opened();
    assert!(t.svc.show_soft_input(w(100)));
    assert!(t.svc.hide_soft_input(w(100)));
}

#[test]
fn repeated_show_is_not_dispatched_again_while_shown() {
    // report_animating_insets_types: "We already called showSoftInput on the IME"
    let mut t = opened();
    assert!(t.svc.ime_requested_changed(Some(w(100)), true, None));
    t.fx();
    assert!(!t.svc.ime_requested_changed(Some(w(100)), true, None));
    assert_eq!(T::count_show(&t.fx()), 0);
}

#[test]
fn without_report_animating_insets_types_every_show_is_dispatched() {
    let mut cfg = ImeConfig::default();
    cfg.report_animating_insets_types = false;
    let mut t = T::with(cfg);
    t.client(1);
    t.open(Start::new(1, 100));
    t.fx();
    t.svc.ime_requested_changed(Some(w(100)), true, None);
    t.svc.ime_requested_changed(Some(w(100)), true, None);
    assert_eq!(T::count_show(&t.fx()), 2);
}

#[test]
fn hide_follows_show() {
    let mut t = opened();
    t.svc.ime_requested_changed(Some(w(100)), true, None);
    t.fx();
    assert!(t.svc.ime_requested_changed(Some(w(100)), false, None));
    let fx = t.fx();
    assert!(matches!(
        &fx[..],
        [
            Effect::Ime(ImeEffect::Hide { reason: ShowHideReason::HideSoftInput, .. }),
            Effect::ImeToggleRequested { show: false, .. },
        ]
    ), "{fx:#?}");
    assert!(!t.svc.is_input_shown(0));
    assert!(!t.svc.is_requested_ime_visible(0, w(100)));
}

#[test]
fn hide_without_show_does_nothing() {
    // hideCurrentInputLocked: shouldHideSoftInput == false
    let mut t = opened();
    assert!(!t.svc.ime_requested_changed(Some(w(100)), false, None));
    assert_eq!(T::count_hide(&t.fx()), 0);
}

#[test]
fn hide_is_accepted_when_only_the_ime_window_state_says_active() {
    // Even if mInputShown is false the app's hide is honoured when IME_ACTIVE is set (CTS since Eclair).
    let mut t = opened();
    let ime = t.ime_token();
    t.svc.ime_set_window_status(ime, ime_vis::ACTIVE, back_disposition::DEFAULT).unwrap();
    t.fx();
    assert!(!t.svc.is_input_shown(0));
    assert!(t.svc.ime_requested_changed(Some(w(100)), false, None));
    assert_eq!(T::count_hide(&t.fx()), 1);
}

#[test]
fn show_requested_before_the_keyboard_is_ready_is_replayed() {
    // showCurrentInputLocked: not ready -> mCurStatsToken kept; attachNewInputLocked re-issues the show
    let mut t = T::new();
    t.client(1);
    t.start(Start::new(1, 100));
    t.fx();
    assert!(!t.svc.ime_requested_changed(Some(w(100)), true, None));
    assert_eq!(T::count_show(&t.fx()), 0);
    assert!(t.svc.is_requested_ime_visible(0, w(100)));

    let fx = t.connect_ime();
    let i_start = idx!(fx, Effect::Ime(ImeEffect::StartInput { .. })).unwrap();
    let i_show = idx!(fx, Effect::Ime(ImeEffect::Show { reason: ShowHideReason::ShowSoftInput, .. })).unwrap();
    let i_done = idx!(fx, Effect::ClientOnBindMethod { .. }).unwrap();
    assert!(i_start < i_show && i_show < i_done, "{fx:#?}");
    assert!(t.svc.is_input_shown(0));
}

#[test]
fn hide_before_the_keyboard_is_ready_cancels_the_pending_show() {
    let mut t = T::new();
    t.client(1);
    t.start(Start::new(1, 100));
    t.svc.ime_requested_changed(Some(w(100)), true, None);
    t.svc.ime_requested_changed(Some(w(100)), false, None);
    t.fx();
    let fx = t.connect_ime();
    assert_eq!(T::count_show(&fx), 0);
    assert!(!t.svc.is_input_shown(0));
}

#[test]
fn requested_visibility_survives_an_editor_restart_in_the_same_window() {
    // setWindowState: a window still focused with an editor inherits the requested visibility
    let mut t = opened();
    t.svc.ime_requested_changed(Some(w(100)), true, None);
    t.fx();
    t.start(Start::new(1, 100).restart());
    let fx = t.fx();
    assert!(t.svc.is_requested_ime_visible(0, w(100)));
    // already shown: no second show (the IME keeps its window across startInput)
    assert_eq!(T::count_show(&fx), 0);
    assert!(t.svc.is_input_shown(0));
}

#[test]
fn restart_reshows_when_the_flag_that_suppresses_duplicates_is_off() {
    let mut cfg = ImeConfig::default();
    cfg.report_animating_insets_types = false;
    let mut t = T::with(cfg);
    t.client(1);
    t.open(Start::new(1, 100));
    t.svc.ime_requested_changed(Some(w(100)), true, None);
    t.fx();
    t.start(Start::new(1, 100).restart());
    assert_eq!(T::count_show(&t.fx()), 1);
}

#[test]
fn a11y_hidden_keyboard_blocks_show_and_restores_afterwards() {
    // ImeVisibilityPolicy: SHOW_MODE_HIDDEN is temporary: the requested visibility is kept
    let mut t = opened();
    t.svc.ime_requested_changed(Some(w(100)), true, None);
    t.fx();

    t.svc.set_a11y_soft_keyboard_hidden(true);
    assert_eq!(T::vis_calls(&t.fx()), vec![(1, false)]);
    // the client reacts: requested visible types change -> hide
    assert!(t.svc.ime_requested_changed(Some(w(100)), false, None));
    assert_eq!(T::count_hide(&t.fx()), 1);
    assert!(t.svc.is_requested_ime_visible(0, w(100)), "the a11y hide must not forget the request");
    // while a11y forbids it, shows are refused
    assert!(!t.svc.ime_requested_changed(Some(w(100)), true, None));
    assert_eq!(T::count_show(&t.fx()), 0);

    t.svc.set_a11y_soft_keyboard_hidden(false);
    assert_eq!(T::vis_calls(&t.fx()), vec![(1, true)]);
}

#[test]
fn show_before_system_ready_is_refused() {
    let mut t = opened();
    t.svc.system_ready = false;
    assert!(!t.svc.ime_requested_changed(Some(w(100)), true, None));
    assert_eq!(T::count_show(&t.fx()), 0);
}

#[test]
fn keyboard_can_ask_to_be_shown_and_hidden() {
    // showMySoftInputLocked / hideMySoftInputLocked: current client AND focused window client are told
    let mut t = opened();
    let ime = t.ime_token();
    t.svc.ime_show_my_soft_input(ime, None).unwrap();
    assert_eq!(T::vis_calls(&t.fx()), vec![(1, true), (1, true)]);
    t.svc.ime_hide_my_soft_input(ime, None).unwrap();
    assert_eq!(T::vis_calls(&t.fx()), vec![(1, false), (1, false)]);
}

#[test]
fn privileged_ops_with_a_wrong_token_are_refused() {
    let mut t = opened();
    let bad = ImeToken(424242);
    assert_eq!(t.svc.ime_show_my_soft_input(bad, None), Err(ImeError::InvalidImeToken));
    assert_eq!(t.svc.ime_set_window_status(bad, 3, 0), Err(ImeError::InvalidImeToken));
    assert_eq!(t.svc.ime_window_visible(bad, 100), Err(ImeError::InvalidImeToken));
    assert_eq!(t.svc.ime_report_fullscreen_mode(bad, true), Err(ImeError::InvalidImeToken));
    assert_eq!(t.svc.ime_report_start_input(bad, InputToken(1)), Err(ImeError::InvalidImeToken));
    assert!(t.fx().is_empty());
}

#[test]
fn show_my_soft_input_without_a_client_is_an_illegal_state() {
    let mut t = opened();
    let ime = t.ime_token();
    t.svc.window_focus_lost(w(100));
    t.fx();
    assert!(matches!(t.svc.ime_show_my_soft_input(ime, None), Err(ImeError::IllegalState(_))));
}

#[test]
fn hide_input_method_asks_the_focused_client_to_hide() {
    // InputMethodManagerInternal.hideInputMethod -> MSG_HIDE_INPUT_METHOD
    let mut t = opened();
    t.svc.hide_input_method(ShowHideReason::HideByPolicy, 0);
    assert_eq!(T::vis_calls(&t.fx()), vec![(1, false)]);
}

#[test]
fn hide_soft_input_from_server_for_test_hides_the_focused_window_input() {
    let mut t = opened();
    t.svc.ime_requested_changed(Some(w(100)), true, None);
    t.fx();
    t.svc.hide_soft_input_from_server_for_test();
    assert_eq!(T::count_hide(&t.fx()), 1);
}

// ---- IME window status and the IME inset -----------------------------------------------------

#[test]
fn keyboard_window_visible_publishes_the_ime_inset() {
    let mut t = opened();
    t.svc.ime_requested_changed(Some(w(100)), true, None);
    t.fx();
    let ime = t.ime_token();
    t.svc.ime_window_visible(ime, 800).unwrap();
    let fx = t.fx();
    assert_eq!(T::insets(&fx), vec![(0, 800, true)]);
    assert!(fx.iter().any(|e| matches!(
        e,
        Effect::ImeWindowStatus { display: 0, vis: 3, back_disposition: 0, show_switcher: false }
    )), "{fx:#?}");
    // IME visible -> back dismisses the IME
    assert!(fx.iter().any(|e| matches!(e, Effect::SetDismissImeOnBackKeyPressed { dismiss: true })));
    assert_eq!(t.svc.ime_inset(0), (true, 800));
    assert_eq!(t.svc.get_input_method_window_visible_height(c(1)), Ok(800));
}

#[test]
fn same_inset_is_not_republished_but_a_new_height_is() {
    let mut t = opened();
    let ime = t.ime_token();
    t.svc.ime_window_visible(ime, 800).unwrap();
    t.fx();
    t.svc.ime_window_visible(ime, 800).unwrap();
    assert!(T::insets(&t.fx()).is_empty());
    t.svc.ime_window_visible(ime, 950).unwrap();
    assert_eq!(T::insets(&t.fx()), vec![(0, 950, true)]);
}

#[test]
fn keyboard_window_hidden_removes_the_inset_but_stays_active() {
    let mut t = opened();
    let ime = t.ime_token();
    t.svc.ime_window_visible(ime, 800).unwrap();
    t.fx();
    t.svc.ime_window_hidden(ime).unwrap();
    let fx = t.fx();
    assert_eq!(T::insets(&fx), vec![(0, 0, false)]);
    assert_eq!(t.svc.ime_window_vis(0), ime_vis::ACTIVE, "input is still started");
    assert_eq!(t.svc.get_input_method_window_visible_height(c(1)), Ok(0));
}

#[test]
fn visible_height_is_zero_for_a_client_without_ime_focus() {
    // canInteractWithImeLocked
    let mut t = opened();
    t.client(2);
    let ime = t.ime_token();
    t.svc.ime_window_visible(ime, 800).unwrap();
    assert_eq!(t.svc.get_input_method_window_visible_height(c(2)), Ok(0));
    assert!(matches!(t.svc.get_input_method_window_visible_height(c(9)), Err(ImeError::IllegalArgument(_))));
}

#[test]
fn imperceptible_window_masks_the_visible_bit_in_the_status() {
    // reportPerceptible -> updateSystemUiLocked
    let mut t = opened();
    let ime = t.ime_token();
    t.svc.ime_window_visible(ime, 800).unwrap();
    t.fx();
    t.svc.report_perceptible(w(100), false);
    let fx = t.fx();
    assert!(fx.iter().any(|e| matches!(e, Effect::ImeWindowStatus { vis: 1, .. })), "{fx:#?}");
    // an unchanged value is not re-reported; perceptible again restores the bit
    t.svc.report_perceptible(w(100), false);
    assert!(t.fx().is_empty());
    t.svc.report_perceptible(w(100), true);
    assert!(t.fx().iter().any(|e| matches!(e, Effect::ImeWindowStatus { vis: 3, .. })));
    // another window's report is ignored
    t.svc.report_perceptible(w(555), false);
    assert!(t.fx().is_empty());
}

#[test]
fn back_disposition_decides_whether_back_dismisses() {
    let mut t = opened();
    let ime = t.ime_token();
    let vis = ime_vis::ACTIVE | ime_vis::VISIBLE;
    t.svc.ime_set_window_status(ime, vis, back_disposition::WILL_NOT_DISMISS).unwrap();
    assert!(t.fx().iter().any(|e| matches!(e, Effect::ImeWindowStatus { back_disposition: 1, .. })));
    // dismiss stays false (already false: not re-emitted)
    t.svc.ime_set_window_status(ime, vis, back_disposition::WILL_DISMISS).unwrap();
    assert!(t.fx().iter().any(|e| matches!(e, Effect::SetDismissImeOnBackKeyPressed { dismiss: true })));
    t.svc.ime_set_window_status(ime, vis, back_disposition::WILL_NOT_DISMISS).unwrap();
    assert!(t.fx().iter().any(|e| matches!(e, Effect::SetDismissImeOnBackKeyPressed { dismiss: false })));
    t.svc.ime_set_window_status(ime, ime_vis::ACTIVE, back_disposition::DEFAULT).unwrap();
    // DEFAULT: dismiss iff the IME is visible
    assert!(t.fx().iter().all(|e| !matches!(e, Effect::SetDismissImeOnBackKeyPressed { dismiss: true })));
}

#[test]
fn window_status_from_a_display_that_is_not_focused_is_ignored() {
    // setImeWindowStatusLocked: tokenDisplayId != topFocusedDisplayId && != FALLBACK_DISPLAY_ID
    let mut t = T::new();
    t.svc.add_client(c(5), ConnectionId(55), 3, uid_of(5), 5).unwrap();
    t.env.borrow_mut().packages.insert("app5".into(), uid_of(5));
    t.env.borrow_mut().window_displays.insert(w(500), 3);
    t.open(Start::new(5, 500));
    t.fx();
    t.env.borrow_mut().top_focused = 0;
    let ime = t.ime_token();
    t.svc.ime_set_window_status(ime, 3, 0).unwrap();
    assert!(t.fx().is_empty());
    assert_eq!(t.svc.ime_window_vis(0), 0);
    t.env.borrow_mut().top_focused = 3;
    t.svc.ime_set_window_status(ime, 3, 0).unwrap();
    assert!(!t.fx().is_empty());
}

#[test]
fn ime_switcher_button_is_offered_with_two_imes() {
    // shouldShowImeSwitcherLocked -> hasMultipleSubtypesForSwitcher
    let mut t = T::with(two_imes());
    t.client(1);
    t.open(Start::new(1, 100));
    t.fx();
    let ime = t.ime_token();
    t.svc.ime_window_visible(ime, 700).unwrap();
    let fx = t.fx();
    assert!(fx.iter().any(|e| matches!(e, Effect::ImeWindowStatus { show_switcher: true, .. })), "{fx:#?}");
    assert!(t.svc.should_show_ime_switcher_button_for_test());
}

#[test]
fn input_target_going_away_hides_the_ime_only_with_a_layering_overlay() {
    // ImeVisibilityStateComputer.onImeInputTargetVisibilityChanged
    let mut t = opened();
    t.svc.on_ime_input_target_visibility_changed(w(100), true);
    t.svc.on_ime_input_target_visibility_changed(w(100), false);
    assert!(T::vis_calls(&t.fx()).is_empty());

    t.svc.set_has_visible_ime_layering_overlay(true);
    t.svc.on_ime_input_target_visibility_changed(w(100), true);
    t.svc.on_ime_input_target_visibility_changed(w(100), false);
    assert_eq!(T::vis_calls(&t.fx()), vec![(1, false)]);
}

#[test]
fn screen_off_deactivates_the_client_and_hides_the_status() {
    // handleSetInteractive
    let mut t = opened();
    let ime = t.ime_token();
    t.svc.ime_window_visible(ime, 700).unwrap();
    t.fx();
    t.svc.set_interactive(false);
    let fx = t.fx();
    assert!(idx!(fx, Effect::ClientSetInteractive { interactive: false, .. }).is_some());
    assert!(fx.iter().any(|e| matches!(e, Effect::ImeWindowStatus { vis: 0, .. })));
    t.svc.set_interactive(true);
    let fx = t.fx();
    assert!(idx!(fx, Effect::ClientSetInteractive { interactive: true, .. }).is_some());
    assert!(fx.iter().any(|e| matches!(e, Effect::ImeWindowStatus { vis: 3, .. })));
}

#[test]
fn legacy_set_active_protocol_is_available() {
    let mut cfg = ImeConfig::default();
    cfg.use_set_interactive_protocol = false;
    let mut t = T::with(cfg);
    t.client(1);
    t.open(Start::new(1, 100));
    t.fx();
    t.svc.set_interactive(false);
    assert!(idx!(t.fx(), Effect::ClientSetActive { active: false, .. }).is_some());
}

#[test]
fn fullscreen_mode_is_reported_to_the_client() {
    let mut t = opened();
    let ime = t.ime_token();
    t.svc.ime_report_fullscreen_mode(ime, true).unwrap();
    let fx = t.fx();
    assert!(idx!(fx, Effect::ClientReportFullscreenMode { fullscreen: true, .. }).is_some());
    assert!(t.svc.in_fullscreen_mode(0));
    // a new client switch is told the mode too (setActive carries it after the next unbind: reset)
    t.svc.window_focus_lost(w(100));
    t.fx();
}

#[test]
fn tracker_events_cover_a_successful_show() {
    let mut t = opened();
    t.svc.take_effects();
    let tok = TrackerToken(900);
    t.svc.ime_requested_changed(Some(w(100)), true, Some(tok));
    let all = t.svc.take_effects();
    let phases: Vec<TrackerEvent> = all
        .iter()
        .filter_map(|e| match e {
            Effect::Tracker { token, event } if *token == tok => Some(event.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        phases,
        vec![
            TrackerEvent::Progress(TrackerPhase::ServerSystemReady),
            TrackerEvent::Progress(TrackerPhase::ServerHasIme),
        ]
    );
}

#[test]
fn tracker_reports_waiting_for_the_ime_and_failures() {
    let mut t = T::new();
    t.client(1);
    t.start(Start::new(1, 100));
    t.svc.take_effects();
    let tok = TrackerToken(901);
    t.svc.ime_requested_changed(Some(w(100)), true, Some(tok));
    let all = t.svc.take_effects();
    assert!(all.iter().any(|e| matches!(e, Effect::Tracker { token, event: TrackerEvent::Progress(TrackerPhase::ServerWaitIme) } if *token == tok)));

    // not ready system
    t.svc.system_ready = false;
    let tok2 = TrackerToken(902);
    t.svc.ime_requested_changed(Some(w(100)), true, Some(tok2));
    let all = t.svc.take_effects();
    assert!(all.iter().any(|e| matches!(e, Effect::Tracker { token, event: TrackerEvent::Failed(TrackerPhase::ServerSystemReady) } if *token == tok2)));
}

#[test]
fn remove_ime_surface_only_for_the_focused_window() {
    let mut t = opened();
    t.svc.remove_ime_surface_from_window(w(777));
    assert!(t.fx().is_empty());
    t.svc.remove_ime_surface_from_window(w(100));
    assert!(idx!(t.fx(), Effect::Ime(ImeEffect::RemoveImeSurface)).is_some());
}

#[test]
fn ime_trace_flag_is_pushed_to_every_client() {
    let mut t = T::new();
    t.client(1);
    t.client(2);
    t.svc.set_ime_trace_enabled(true);
    let fx = t.fx();
    assert_eq!(count!(fx, Effect::ClientSetImeTraceEnabled { enabled: true, .. }), 2);
    assert!(t.svc.is_ime_trace_enabled());
}
