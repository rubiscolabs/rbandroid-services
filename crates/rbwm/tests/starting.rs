//! The starting window (splash screen) lifecycle: added for an activity that has not drawn, removed when its first window drew (after the
//! effects that show that window), when it is destroyed, when its task goes away, and by the safety timeout; never twice, never late.

mod common;
use common::*;
use rbwm::*;

fn added(e: &[Effect]) -> usize {
    count(e, |e| matches!(e, Effect::StartingWindowAdded { .. }))
}
fn removed(e: &[Effect]) -> Vec<StartingRemoval> {
    e.iter().filter_map(|e| if let Effect::StartingWindowRemoved { reason, .. } = e { Some(*reason) } else { None }).collect()
}

/// A task + activity that is visible but has no window yet (the process is still starting).
fn cold_activity(wm: &mut WindowManager) -> TokenId {
    open_sessions(wm);
    let (_, tok) = fullscreen_task(wm, 10, 100);
    wm.take_effects();
    tok
}

#[test]
fn a_cold_activity_gets_one_starting_window_with_a_timeout() {
    let mut wm = phone();
    let tok = cold_activity(&mut wm);
    assert_eq!(wm.add_starting_window(tok), Ok(true));
    let e = wm.take_effects();
    assert_eq!(added(&e), 1);
    assert!(e.iter().any(|e| matches!(e, Effect::StartingWindowAdded { token, task } if *token == tok && *task == TaskId(10))));
    assert!(e.iter().any(|e| matches!(e, Effect::ScheduleStartingTimeout { token, delay_ms } if *token == tok && *delay_ms == STARTING_WINDOW_TIMEOUT_MS)));
    assert!(wm.has_starting_window(tok));
    // asking again changes nothing
    assert_eq!(wm.add_starting_window(tok), Ok(false));
    assert!(wm.take_effects().is_empty());
    // unknown tokens and non-activity tokens are errors
    assert!(wm.add_starting_window(TokenId(7)).is_err());
}

#[test]
fn it_stays_while_the_app_adds_a_window_and_goes_after_the_first_draw_showed_it() {
    let mut wm = phone();
    let tok = cold_activity(&mut wm);
    wm.add_starting_window(tok).unwrap();
    wm.take_effects();

    // the app adds its window and asks for a surface: not drawn yet, the splash stays
    let attrs = app_attrs(tok);
    wm.add_window(APP_SESSION, AddWindowRequest::new(500, attrs.clone())).unwrap();
    wm.relayout(APP_SESSION, WindowId(500), Some(attrs), -1, -1, rbwm::consts::VIEW_VISIBLE, 0, 1, 0, true, true).unwrap();
    let e = wm.take_effects();
    assert!(removed(&e).is_empty(), "the window exists but has not drawn");
    assert!(wm.has_starting_window(tok));

    // finishDrawing: the layer is shown, THEN the splash goes (the order is the point: no frame without either)
    wm.finish_drawing(APP_SESSION, WindowId(500), 0, true);
    let e = wm.take_effects();
    assert_eq!(removed(&e), [StartingRemoval::Drawn]);
    let show = e.iter().position(|e| matches!(e, Effect::SetLayerVisible { visible: true, .. })).unwrap();
    let drawn = e.iter().position(|e| matches!(e, Effect::ActivityDrawn { .. })).unwrap();
    let gone = e.iter().position(|e| matches!(e, Effect::StartingWindowRemoved { .. })).unwrap();
    assert!(show < gone && drawn < gone, "shown {show}, drawn {drawn}, removed {gone}");
    assert!(!wm.has_starting_window(tok));

    // a later redraw (resize, hide / show) does not bring it back or remove it twice
    wm.set_app_visibility(tok, false);
    wm.set_app_visibility(tok, true);
    assert!(removed(&wm.take_effects()).is_empty());
    assert_eq!(wm.add_starting_window(tok), Ok(false), "the activity has drawn: no splash needed any more");
}

#[test]
fn a_dialog_or_sub_window_drawing_first_does_not_end_it() {
    let mut wm = phone();
    let tok = cold_activity(&mut wm);
    wm.add_starting_window(tok).unwrap();
    wm.take_effects();
    // the activity's main window is not drawn: only it counts
    let attrs = app_attrs(tok);
    wm.add_window(APP_SESSION, AddWindowRequest::new(500, attrs.clone())).unwrap();
    wm.relayout(APP_SESSION, WindowId(500), Some(attrs), -1, -1, rbwm::consts::VIEW_VISIBLE, 0, 1, 0, true, true).unwrap();
    assert!(removed(&wm.take_effects()).is_empty());
    assert!(wm.has_starting_window(tok));
}

#[test]
fn destroying_the_activity_or_removing_its_task_removes_it_once() {
    let mut wm = phone();
    let tok = cold_activity(&mut wm);
    wm.add_starting_window(tok).unwrap();
    wm.take_effects();
    wm.remove_app_token(tok);
    let e = wm.take_effects();
    assert_eq!(removed(&e), [StartingRemoval::Destroyed]);
    wm.remove_app_token(tok);
    assert!(removed(&wm.take_effects()).is_empty());

    // the task goes with its activities
    let (task, tok2) = fullscreen_task(&mut wm, 11, 101);
    wm.add_starting_window(tok2).unwrap();
    wm.take_effects();
    wm.remove_task(task);
    assert_eq!(removed(&wm.take_effects()), [StartingRemoval::Destroyed]);
}

#[test]
fn the_timeout_removes_a_splash_that_never_drew_and_is_harmless_after() {
    let mut wm = phone();
    let tok = cold_activity(&mut wm);
    wm.add_starting_window(tok).unwrap();
    wm.take_effects();
    wm.starting_window_timeout(tok);
    assert_eq!(removed(&wm.take_effects()), [StartingRemoval::TimedOut]);
    wm.starting_window_timeout(tok);
    assert!(wm.take_effects().is_empty());

    // a splash that already left because the window drew is not removed again by its timer
    let (_, tok2) = fullscreen_task(&mut wm, 12, 102);
    wm.add_starting_window(tok2).unwrap();
    show_window(&mut wm, APP_SESSION, 600, app_attrs(tok2));
    wm.take_effects();
    wm.starting_window_timeout(tok2);
    assert!(wm.take_effects().is_empty());
}

#[test]
fn an_activity_that_already_drew_needs_none() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    wm.take_effects();
    assert_eq!(wm.add_starting_window(tok), Ok(false));
    assert!(wm.take_effects().is_empty());
}

fn transferred(e: &[Effect]) -> Vec<(TokenId, TokenId)> {
    e.iter().filter_map(|e| if let Effect::StartingWindowTransferred { from, to, .. } = e { Some((*from, *to)) } else { None }).collect()
}

/// `ActivityRecord.transferStartingWindow`: Luanti's `MainActivity` starts `GameActivity` in its task and finishes before it drew anything; the
/// splash must stay up until the second one draws, not vanish with the first (an empty window in between).
#[test]
fn an_activity_that_finishes_undrawn_hands_its_splash_to_the_next_one_of_its_task() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, a) = fullscreen_task(&mut wm, 10, 100);
    wm.add_starting_window(a).unwrap();
    // the trampoline: a second activity in the same task, shown
    let b = TokenId(101);
    wm.add_app_token(b, AppTokenInfo::new(10, "com.example.app", APP_UID)).unwrap();
    wm.set_app_visibility(b, true);
    wm.take_effects();
    wm.remove_app_token(a);
    let e = wm.take_effects();
    assert_eq!(transferred(&e), [(a, b)]);
    assert!(removed(&e).is_empty(), "nothing goes: the splash stays for the next activity");
    assert!(e.iter().any(|e| matches!(e, Effect::ScheduleStartingTimeout { token, .. } if *token == b)));
    assert!(!wm.has_starting_window(a) && wm.has_starting_window(b));
    // the second one draws: now it goes, once
    show_window(&mut wm, APP_SESSION, 700, app_attrs(b));
    let e = wm.take_effects();
    assert_eq!(removed(&e), [StartingRemoval::Drawn]);
    assert!(e.iter().any(|e| matches!(e, Effect::StartingWindowRemoved { token, .. } if *token == b)));
}

#[test]
fn nothing_to_hand_over_to_means_it_goes_with_its_activity() {
    let mut wm = phone();
    let tok = cold_activity(&mut wm);
    wm.add_starting_window(tok).unwrap();
    // another activity in ANOTHER task is no heir
    let (_, other) = fullscreen_task(&mut wm, 11, 101);
    wm.take_effects();
    wm.remove_app_token(tok);
    let e = wm.take_effects();
    assert!(transferred(&e).is_empty());
    assert_eq!(removed(&e), [StartingRemoval::Destroyed]);
    assert!(!wm.has_starting_window(other));

    // an heir that has drawn already is none either
    let (task, first) = fullscreen_task(&mut wm, 12, 102);
    let _ = task;
    wm.add_starting_window(first).unwrap();
    let heir = TokenId(103);
    wm.add_app_token(heir, AppTokenInfo::new(12, "com.example.app", APP_UID)).unwrap();
    wm.set_app_visibility(heir, true);
    show_window(&mut wm, APP_SESSION, 800, app_attrs(heir));
    wm.take_effects();
    wm.remove_app_token(first);
    let e = wm.take_effects();
    assert!(transferred(&e).is_empty(), "{e:?}");
}

#[test]
fn removing_the_task_ends_a_handed_over_splash_with_the_last_activity() {
    let mut wm = phone();
    let (task, a) = {
        open_sessions(&mut wm);
        fullscreen_task(&mut wm, 10, 100)
    };
    wm.add_starting_window(a).unwrap();
    let b = TokenId(101);
    wm.add_app_token(b, AppTokenInfo::new(10, "com.example.app", APP_UID)).unwrap();
    wm.set_app_visibility(b, true);
    wm.take_effects();
    wm.remove_task(task);
    let e = wm.take_effects();
    // however the tokens are visited, exactly one removal comes out and nothing stays
    assert_eq!(removed(&e), [StartingRemoval::Destroyed]);
    assert!(!wm.has_starting_window(a) && !wm.has_starting_window(b));
}

/// The splash is the task's: when the NEXT activity of the task draws while the first one (which holds the splash and never will draw) is still
/// there, the splash goes with that first picture.
#[test]
fn the_first_picture_of_any_activity_of_the_task_ends_it() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, a) = fullscreen_task(&mut wm, 10, 100);
    wm.add_starting_window(a).unwrap();
    let b = TokenId(101);
    wm.add_app_token(b, AppTokenInfo::new(10, "com.example.app", APP_UID)).unwrap();
    wm.set_app_visibility(b, true);
    wm.take_effects();
    show_window(&mut wm, APP_SESSION, 700, app_attrs(b));
    let e = wm.take_effects();
    assert_eq!(removed(&e), [StartingRemoval::Drawn]);
    assert!(e.iter().any(|e| matches!(e, Effect::StartingWindowRemoved { token, .. } if *token == a)));
    // and A's destruction afterwards has nothing left to remove
    wm.remove_app_token(a);
    assert!(removed(&wm.take_effects()).is_empty());
}
