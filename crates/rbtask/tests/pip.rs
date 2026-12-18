//! Picture-in-picture: eligibility, entering (client call, auto-enter, `onUserLeaveHint`, request, launch into PiP),
//! the pinned task (paused but visible, not focusable, on top), params, expand and close.
//! Every scenario cites the Android behaviour in `crates/rbtask/src/pipmode.rs`.
mod common;
use common::*;
use rbtask::flags::*;
use rbtask::*;

const PINNED: i32 = 2;

fn pip_info(pkg: &str, cls: &str) -> ActivityInfo {
    let mut i = info(pkg, cls);
    i.flags |= info_flags::SUPPORTS_PICTURE_IN_PICTURE;
    // an activity that supports PiP handles the size changes itself (otherwise it is relaunched when it enters)
    i.config_changes = config_bits::SCREEN_SIZE | config_bits::SMALLEST_SCREEN_SIZE | config_bits::SCREEN_LAYOUT | config_bits::ORIENTATION;
    i
}

fn auto() -> PictureInPictureParams {
    PictureInPictureParams { auto_enter_enabled: Some(true), ..Default::default() }
}

fn ratio(n: i32, d: i32) -> PictureInPictureParams {
    PictureInPictureParams { aspect_ratio: Some(Rational::new(n, d)), ..Default::default() }
}

fn action(t: &str) -> RemoteAction {
    RemoteAction { title: t.into(), content_description: t.into(), enabled: true, should_show_icon: true, icon: 1, action: 2 }
}

/// A resumed single activity task of a PiP capable activity.
fn playing() -> (H, ActivityToken, TaskId) {
    let mut h = H::new();
    let a = pip_info("com.video", "Player");
    h.shell_launch(&a);
    let t = h.newest();
    let task = h.task_of(t);
    assert_eq!(h.st(t), ActivityState::Resumed);
    h.clear();
    (h, t, task)
}

fn pip_cfg(h: &H, task: TaskId) -> Configuration {
    h.tm.task_configuration(task).unwrap()
}

fn config_effects(h: &H, a: ActivityToken) -> Vec<Configuration> {
    h.log
        .iter()
        .filter_map(|e| match e {
            Effect::ConfigChange { token, config, .. } if *token == a => Some(config.clone()),
            _ => None,
        })
        .collect()
}

// ------------------------------------------------------------------------------------------------ entering

#[test]
fn enter_from_a_resumed_activity_pins_the_task_and_pauses_the_activity() {
    let (mut h, a, task) = playing();
    assert_eq!(h.tm.enter_picture_in_picture_mode(a, ratio(16, 9)), Ok(true));
    h.pump();
    // the app is told the new mode through the configuration (windowingMode = PINNED), then it is paused (not stopped)
    let seq = h.seq();
    let cfg_at = seq.iter().position(|s| *s == n("config", a)).expect("config change");
    let pause_at = seq.iter().position(|s| s.starts_with("pause#")).expect("pause");
    assert!(cfg_at < pause_at, "{seq:?}");
    assert!(!seq.iter().any(|s| s.starts_with("stop#") || s.starts_with("destroy#")), "{seq:?}");
    let cfgs = config_effects(&h, a);
    assert_eq!(cfgs.len(), 1);
    assert_eq!(cfgs[0].windowing_mode, PINNED);
    // a small window in the corner: not the full screen
    let b = cfgs[0].bounds;
    let (w, hh) = (b[2] - b[0], b[3] - b[1]);
    assert!(w < 1080 && hh < 2340 && w > 300, "{b:?}");
    assert!((w as f32 / hh as f32 - 16.0 / 9.0).abs() < 0.02, "16:9, got {w}x{hh}");
    // visible, paused, pinned, top of the z-order, never focused
    assert_eq!(h.st(a), ActivityState::Paused);
    assert!(h.tm.activity_visible_requested(a));
    assert!(h.tm.task_in_pip(task) && h.tm.activity_in_pip(a));
    assert_eq!(h.tm.pinned_task(), Some(task));
    assert_eq!(h.tm.focused_task(), None);
    assert_eq!(h.tm.top_resumed_activity(), None);
    assert_eq!(h.tm.task_windowing_mode(task), Some(PINNED));
    // the shell and the task listeners are told
    assert!(h.log.iter().any(|e| matches!(e, Effect::PipModeChanged { task: t, pinned: true } if *t == task)));
    assert!(h.log.iter().any(|e| matches!(e, Effect::ActivityPinned { task: t, package, .. } if *t == task && package == "com.video")));
    // entering again is true and changes nothing
    h.clear();
    assert_eq!(h.tm.enter_picture_in_picture_mode(a, ratio(1, 1)), Ok(true));
    h.pump();
    assert!(h.seq().is_empty());
}

#[test]
fn the_pip_activity_pause_is_the_only_pause_and_it_is_not_user_leaving() {
    let (mut h, a, _) = playing();
    h.tm.enter_picture_in_picture_mode(a, PictureInPictureParams::default()).unwrap();
    h.pump();
    let pauses: Vec<_> = h
        .log
        .iter()
        .filter_map(|e| match e {
            Effect::Pause { token, user_leaving, auto_entering_pip, finishing, .. } if *token == a => Some((*user_leaving, *auto_entering_pip, *finishing)),
            _ => None,
        })
        .collect();
    assert_eq!(pauses, vec![(false, false, false)]);
}

#[test]
fn a_device_or_activity_without_picture_in_picture_throws_like_android() {
    // the manifest flag
    let mut h = H::new();
    let plain = info("com.plain", "Main");
    h.shell_launch(&plain);
    let a = h.newest();
    let e = h.tm.enter_picture_in_picture_mode(a, PictureInPictureParams::default()).unwrap_err();
    assert_eq!(e, TaskError::IllegalState("enterPictureInPictureMode: Current activity does not support picture-in-picture.".into()));
    let e = h.tm.set_picture_in_picture_params(a, PictureInPictureParams::default()).unwrap_err();
    assert_eq!(e, TaskError::IllegalState("setPictureInPictureParams: Current activity does not support picture-in-picture.".into()));
    // the system feature
    let mut cfg = TaskManagerConfig::default();
    cfg.pip.supported = false;
    let mut h = H::with_config(cfg);
    h.shell_launch(&pip_info("com.video", "Player"));
    let a = h.newest();
    let e = h.tm.enter_picture_in_picture_mode(a, PictureInPictureParams::default()).unwrap_err();
    assert_eq!(e, TaskError::IllegalState("enterPictureInPictureMode: Device doesn't support picture-in-picture mode.".into()));
    // an unknown activity
    let mut h = H::new();
    h.shell_launch(&pip_info("com.video", "Player"));
    let e = h.tm.enter_picture_in_picture_mode(ActivityToken(9999), PictureInPictureParams::default()).unwrap_err();
    assert!(matches!(e, TaskError::IllegalState(m) if m.contains("Can't find activity")));
}

#[test]
fn aspect_ratio_limits_are_inclusive_and_the_message_is_androids() {
    let (mut h, a, _) = playing();
    // 0.41841004184 .. 2.39
    for (n_, d, ok) in [(41841004, 100000000, true), (2390, 1000, true), (4184, 10000, false), (2391, 1000, false), (1, 100, false), (100, 1, false), (1, 1, true)] {
        let r = h.tm.set_picture_in_picture_params(a, ratio(n_, d));
        match (r, ok) {
            (Ok(()), true) => {}
            (Err(TaskError::IllegalArgument(m)), false) => assert_eq!(m, "setPictureInPictureParams: Aspect ratio is too extreme (must be between 0.418410 and 2.390000)."),
            (r, _) => panic!("{n_}/{d}: {r:?}"),
        }
    }
    // the same check on enter, and nothing happens
    let e = h.tm.enter_picture_in_picture_mode(a, ratio(10, 1)).unwrap_err();
    assert!(matches!(e, TaskError::IllegalArgument(_)));
    assert!(!h.tm.activity_in_pip(a));
}

#[test]
fn expanded_aspect_ratio_must_be_extreme_when_the_device_supports_it() {
    let mut cfg = TaskManagerConfig::default();
    cfg.pip.expanded_supported = true;
    let mut h = H::with_config(cfg);
    h.shell_launch(&pip_info("com.video", "Player"));
    let a = h.newest();
    let mut p = PictureInPictureParams::default();
    p.expanded_aspect_ratio = Some(Rational::new(1, 1));
    assert!(matches!(h.tm.set_picture_in_picture_params(a, p.clone()), Err(TaskError::IllegalArgument(m)) if m.contains("not extreme enough")));
    p.expanded_aspect_ratio = Some(Rational::new(3, 1));
    assert!(h.tm.set_picture_in_picture_params(a, p.clone()).is_ok());
    p.expanded_aspect_ratio = Some(Rational::new(1, 3));
    assert!(h.tm.set_picture_in_picture_params(a, p).is_ok());
    // without the feature the value is not looked at
    let (mut h, a, _) = playing();
    let mut p = PictureInPictureParams::default();
    p.expanded_aspect_ratio = Some(Rational::new(1, 1));
    assert!(h.tm.set_picture_in_picture_params(a, p).is_ok());
}

#[test]
fn changing_the_aspect_ratio_more_than_60_times_a_minute_is_refused() {
    let (mut h, a, _) = playing();
    h.at(1000);
    // the first set has no previous ratio to differ from; then 59 changes fit in the quota too (60 events)
    for i in 0..62 {
        let r = h.tm.set_picture_in_picture_params(a, ratio(100 + i, 100));
        if i < 61 {
            assert!(r.is_ok(), "change {i}: {r:?}");
        } else {
            assert!(matches!(r, Err(TaskError::IllegalState(m)) if m == "setPictureInPictureParams: Too many PiP aspect ratio change requests from com.video"));
        }
    }
    // a minute later the quota is back
    h.at(1000 + 60_001);
    assert!(h.tm.set_picture_in_picture_params(a, ratio(120, 100)).is_ok());
    // setting the same ratio again is never counted
    for _ in 0..100 {
        assert!(h.tm.set_picture_in_picture_params(a, ratio(120, 100)).is_ok());
    }
}

#[test]
fn only_the_top_resumed_activity_of_its_task_that_is_allowed_to_can_enter() {
    // appops denied
    struct Deny;
    impl Policy for Deny {
        fn check_permission(&self, _: &str, _: Pid, _: Uid) -> bool {
            true
        }
        fn check_pip_app_op(&self, _: Uid, _: &str) -> bool {
            false
        }
    }
    let mut h = H::with_policy(TaskManagerConfig::default(), Box::new(Deny));
    h.shell_launch(&pip_info("com.video", "Player"));
    let a = h.newest();
    assert_eq!(h.tm.enter_picture_in_picture_mode(a, PictureInPictureParams::default()), Ok(false));
    assert!(!h.tm.activity_in_pip(a));

    // lock task mode
    let (mut h, a, _) = playing();
    h.tm.set_lock_task_mode(true);
    assert_eq!(h.tm.enter_picture_in_picture_mode(a, PictureInPictureParams::default()), Ok(false));
    h.tm.set_lock_task_mode(false);

    // not the top activity of the task: a trampoline from below cannot enter
    let (mut h, a, task) = playing();
    let b = info("com.video", "Other");
    h.launch_from(a, &b, 0);
    assert_eq!(h.top_of(task), h.newest());
    assert_eq!(h.tm.enter_picture_in_picture_mode(a, PictureInPictureParams::default()), Ok(false));

    // a stopped activity (the shell hid the task for good): only "before stopping" states can
    let (mut h, a, task) = playing();
    h.visible(task, false);
    // the task switch flag lets it enter while it pauses, but once stopped it is too late
    h.advance(20_000);
    assert!(matches!(h.st(a), ActivityState::Stopped));
    assert_eq!(h.tm.enter_picture_in_picture_mode(a, PictureInPictureParams::default()), Ok(false));
}

#[test]
fn params_merge_truncate_and_clear_like_copy_only_set() {
    let (mut h, a, _) = playing();
    let mut p = ratio(16, 9);
    p.actions = Some((0..5).map(|i| action(&format!("a{i}"))).collect());
    p.title = Some("Title".into());
    h.tm.set_picture_in_picture_params(a, p).unwrap();
    let got = h.tm.activity_pip_params(a).unwrap();
    assert_eq!(got.actions.as_ref().unwrap().len(), 3, "config_pictureInPictureMaxNumberOfActions = 3");
    assert_eq!(got.title.as_deref(), Some("Title"));
    // a call that sets only the subtitle keeps the rest; the expanded ratio is copied either way
    let mut p2 = PictureInPictureParams::default();
    p2.subtitle = Some("Sub".into());
    h.tm.set_picture_in_picture_params(a, p2).unwrap();
    let got = h.tm.activity_pip_params(a).unwrap();
    assert_eq!(got.aspect_ratio, Some(Rational::new(16, 9)));
    assert_eq!(got.title.as_deref(), Some("Title"));
    assert_eq!(got.subtitle.as_deref(), Some("Sub"));
    assert_eq!(got.actions.as_ref().unwrap().len(), 3);
    // an explicit empty list removes the actions
    let mut p3 = PictureInPictureParams::default();
    p3.actions = Some(vec![]);
    h.tm.set_picture_in_picture_params(a, p3).unwrap();
    assert!(h.tm.activity_pip_params(a).unwrap().actions.unwrap().is_empty());
    // `empty()`
    assert!(PictureInPictureParams::default().empty());
    assert!(!ratio(1, 1).empty());
    // RecentTaskInfo.pictureInPictureParams: none until something was set
    let (h2, _, task2) = playing();
    assert_eq!(h2.tm.task_pip_params(task2), None);
    assert!(h.tm.task_pip_params(h.task_of(a)).is_some());
}

#[test]
fn source_rect_hint_is_made_relative_to_the_display() {
    let (mut h, a, task) = playing();
    let mut c = pip_cfg(&h, task);
    c.bounds = [100, 200, 900, 1400];
    h.tm.set_task_configuration(task, c);
    h.pump();
    let mut p = PictureInPictureParams::default();
    p.source_rect_hint = Some([10, 20, 110, 220]);
    h.tm.set_picture_in_picture_params(a, p).unwrap();
    assert_eq!(h.tm.activity_pip_params(a).unwrap().source_rect_hint, Some([110, 220, 210, 420]));
}

// ------------------------------------------------------------------------------------------------ the window

#[test]
fn entry_bounds_are_the_shell_default_size_in_the_bottom_right_corner() {
    let (mut h, a, task) = playing();
    h.tm.set_pip_display_insets([0, 88, 0, 56]);
    h.tm.enter_picture_in_picture_mode(a, ratio(16, 9)).unwrap();
    let b = pip_cfg(&h, task).bounds;
    let edge = (16.0f32 * 420.0 / 160.0 + 0.5).floor() as i32; // 16dp at 420 dpi
    assert_eq!(b[2], 1080 - edge);
    assert_eq!(b[3], 2340 - 56 - edge);
    // default size: 60 % of the max size (the whole shorter edge for 16:9)
    assert_eq!(b[2] - b[0], (1080.0f32 * 0.6 + 0.5).floor() as i32);
    assert_eq!(pip_cfg(&h, task).screen_width_dp, ((b[2] - b[0]) as i64 * 160 / 420) as i32);
    // the default aspect ratio (16:9) when the app gave none
    let (mut h2, a2, t2) = playing();
    h2.tm.enter_picture_in_picture_mode(a2, PictureInPictureParams::default()).unwrap();
    let b2 = pip_cfg(&h2, t2).bounds;
    assert!(((b2[2] - b2[0]) as f32 / (b2[3] - b2[1]) as f32 - 1.7778).abs() < 0.02);
}

#[test]
fn detached_placement_parks_the_window_beyond_every_display() {
    let mut cfg = TaskManagerConfig::default();
    cfg.pip.placement = PipPlacement::Detached;
    let mut h = H::with_config(cfg);
    h.shell_launch(&pip_info("com.video", "Player"));
    let a = h.newest();
    let task = h.task_of(a);
    h.tm.enter_picture_in_picture_mode(a, ratio(1, 1)).unwrap();
    let b = pip_cfg(&h, task).bounds;
    assert_eq!((b[0], b[1]), (PARK_X, 0));
    assert!(b[2] - b[0] > 100 && b[3] - b[1] == b[2] - b[0], "square: {b:?}");
}

#[test]
fn a_new_aspect_ratio_resizes_the_pinned_window_around_its_centre() {
    let (mut h, a, task) = playing();
    h.tm.set_pip_display_insets([0, 88, 0, 56]);
    h.tm.enter_picture_in_picture_mode(a, ratio(16, 9)).unwrap();
    h.pump();
    let before = pip_cfg(&h, task).bounds;
    h.clear();
    h.tm.set_picture_in_picture_params(a, ratio(9, 16)).unwrap();
    h.pump();
    let after = pip_cfg(&h, task).bounds;
    let (w, hh) = (after[2] - after[0], after[3] - after[1]);
    assert!((w as f32 / hh as f32 - 9.0 / 16.0).abs() < 0.02, "{after:?}");
    assert_ne!(before, after);
    assert!(after[0] >= 0 && after[2] <= 1080 && after[1] >= 88 && after[3] <= 2340 - 56, "stays on the display: {after:?}");
    // the app gets the new bounds, the shell the news
    assert_eq!(config_effects(&h, a).len(), 1);
    assert!(h.log.iter().any(|e| matches!(e, Effect::PipParamsChanged { task: t } if *t == task)));
    assert_eq!(pip_cfg(&h, task).windowing_mode, PINNED);
}

#[test]
fn the_user_moving_or_resizing_the_window_keeps_it_pinned() {
    let (mut h, a, task) = playing();
    h.tm.enter_picture_in_picture_mode(a, PictureInPictureParams::default()).unwrap();
    h.pump();
    h.clear();
    assert!(h.tm.pip_set_bounds(task, [100, 100, 640, 460]));
    h.pump();
    assert_eq!(pip_cfg(&h, task).bounds, [100, 100, 640, 460]);
    assert_eq!(pip_cfg(&h, task).windowing_mode, PINNED);
    // a shell that resizes with the generic call cannot unpin it
    let mut c = pip_cfg(&h, task);
    c.windowing_mode = 1;
    c.bounds = [0, 0, 500, 300];
    h.tm.set_task_configuration(task, c);
    h.pump();
    assert_eq!(pip_cfg(&h, task).windowing_mode, PINNED);
    assert!(!h.tm.pip_set_bounds(9999, [0, 0, 1, 1]));
}

#[test]
fn the_pinned_task_stays_on_top_and_is_never_focused_or_sent_back() {
    let (mut h, a, task) = playing();
    h.tm.enter_picture_in_picture_mode(a, ratio(16, 9)).unwrap();
    h.pump();
    // another app launches: it is focused and resumed, the PiP stays on top of it and paused
    let other = info("com.other", "Main");
    h.shell_launch(&other);
    let o = h.newest();
    let ot = h.task_of(o);
    assert_eq!(h.tm.focused_task(), Some(ot));
    assert_eq!(h.st(o), ActivityState::Resumed);
    assert_eq!(h.tm.top_resumed_activity(), Some(o));
    assert_eq!(h.st(a), ActivityState::Paused);
    assert_eq!(h.tm.task_z_order(), vec![ot, task]);
    // focusing / fronting the pinned task changes nothing, back does not take it away
    assert!(h.tm.set_focused_task(task));
    h.pump();
    assert!(h.tm.move_task_to_front(task, 0));
    h.pump();
    assert_eq!(h.tm.focused_task(), Some(ot));
    assert_eq!(h.tm.task_z_order(), vec![ot, task]);
    assert!(!h.tm.move_task_to_back(task));
    // the shell reordering the z-order cannot put it below
    h.tm.set_task_order(&[task, ot]);
    h.pump();
    assert_eq!(h.tm.task_z_order(), vec![ot, task]);
    // the window is clickable (it is visible), and the activity was never stopped
    assert!(h.tm.activity_visible_requested(a));
    assert!(!h.seq().iter().any(|s| *s == n("stop", a)));
}

#[test]
fn an_always_focusable_activity_stays_resumed_in_pip() {
    let mut h = H::new();
    let mut i = pip_info("com.video", "Player");
    i.flags |= info_flags::ALWAYS_FOCUSABLE;
    h.shell_launch(&i);
    let a = h.newest();
    assert_eq!(h.tm.enter_picture_in_picture_mode(a, PictureInPictureParams::default()), Ok(true));
    h.pump();
    assert_eq!(h.st(a), ActivityState::Resumed);
}

// ------------------------------------------------------------------------------------------------ task switch: auto enter, user leave hint

#[test]
fn auto_enter_pip_when_the_shell_hides_the_task() {
    let (mut h, a, task) = playing();
    h.tm.set_picture_in_picture_params(a, auto()).unwrap();
    h.clear();
    h.visible(task, false); // the user went home
    let seq = h.seq();
    let cfg_at = seq.iter().position(|s| *s == n("config", a)).expect("config change to pinned");
    let pause_at = seq.iter().position(|s| s.starts_with("pause#")).expect("pause");
    assert!(cfg_at < pause_at, "{seq:?}");
    let pauses: Vec<_> = h
        .log
        .iter()
        .filter_map(|e| match e {
            Effect::Pause { token, auto_entering_pip, user_leaving, .. } if *token == a => Some((*auto_entering_pip, *user_leaving)),
            _ => None,
        })
        .collect();
    assert_eq!(pauses, vec![(true, false)], "PauseActivityItem(autoEnteringPip) as ATMS.enterPictureInPictureMode sends it");
    // the activity stays visible and paused, in the pinned task, never stopped, although the shell hid its window
    assert_eq!(h.st(a), ActivityState::Paused);
    assert!(h.tm.task_in_pip(task));
    assert!(h.tm.task_is_visible(task), "a pinned task cannot be hidden by the home gesture");
    assert!(h.tm.activity_visible_requested(a));
    assert!(!seq.iter().any(|s| s.starts_with("stop#")));
}

#[test]
fn auto_enter_pip_when_another_app_takes_the_front_and_the_shell_hides_the_old_one() {
    let (mut h, a, task) = playing();
    h.tm.set_picture_in_picture_params(a, auto()).unwrap();
    h.clear();
    let other = info("com.other", "Main");
    h.shell_launch(&other);
    // multi-resume: the shell still shows the first one until it hides it (as the phone shell does after its animation)
    h.visible(task, false);
    assert!(h.tm.task_in_pip(task), "{:?}", h.seq());
    assert_eq!(h.st(a), ActivityState::Paused);
    assert_eq!(h.st(h.newest()), ActivityState::Resumed);
}

#[test]
fn no_auto_enter_without_the_flag_or_when_disallowed_or_when_something_is_pinned() {
    // flag not set: the activity is paused with user leaving and then stopped
    let (mut h, a, task) = playing();
    h.visible(task, false);
    assert!(!h.tm.task_in_pip(task));
    assert!(h.log.iter().any(|e| matches!(e, Effect::Pause { token, user_leaving: true, auto_entering_pip: false, .. } if *token == a)));
    assert!(h.seq().iter().any(|s| *s == n("stop", a)));

    // `disallowEnterPictureInPictureWhileLaunching`
    let (mut h, a, task) = playing();
    h.tm.set_picture_in_picture_params(a, auto()).unwrap();
    let mut req = StartRequest::new(Caller::system(), Intent::main_launcher(ComponentName::new("com.other", "Main")), info("com.other", "Main"));
    req.options.disallow_enter_pip_while_launching = true;
    h.start(req);
    h.visible(task, false); // the shell hides the old window as part of the launch
    assert!(!h.tm.task_in_pip(task), "{:?}", h.seq());
    // a later, unrelated hide would be allowed again
    let (mut h, a, task) = playing();
    h.tm.set_picture_in_picture_params(a, auto()).unwrap();
    h.at(10_000);
    h.visible(task, false);
    assert!(h.tm.task_in_pip(task));

    // another activity is already in PiP: "We don't allow auto-PiP when something else is already pipped"
    let mut h = H::new();
    h.shell_launch(&pip_info("com.one", "Player"));
    let one = h.newest();
    h.shell_launch(&pip_info("com.two", "Player"));
    let two = h.newest();
    let (t1, t2) = (h.task_of(one), h.task_of(two));
    h.tm.enter_picture_in_picture_mode(one, PictureInPictureParams::default()).unwrap();
    h.pump();
    h.tm.set_picture_in_picture_params(two, auto()).unwrap();
    h.visible(t2, false);
    assert!(!h.tm.task_in_pip(t2));
    assert!(h.tm.task_in_pip(t1));
}

#[test]
fn on_user_leave_hint_enter_while_pausing() {
    // no auto-enter: the activity pauses with userLeaving (`onUserLeaveHint`, `onPictureInPictureRequested`) and enters in there
    let mut h = H::new().manual();
    h.auto_process = true;
    h.shell_launch(&pip_info("com.video", "Player"));
    let a = h.newest();
    let task = h.task_of(a);
    h.resumed(a);
    h.idle(a);
    h.clear();
    h.visible(task, false);
    assert!(h.log.iter().any(|e| matches!(e, Effect::Pause { token, user_leaving: true, .. } if *token == a)));
    assert_eq!(h.st(a), ActivityState::Pausing);
    // the app calls enterPictureInPictureMode() from onUserLeaveHint
    assert_eq!(h.tm.enter_picture_in_picture_mode(a, ratio(1, 1)), Ok(true));
    h.pump();
    assert!(h.tm.task_in_pip(task));
    h.paused(a);
    assert_eq!(h.st(a), ActivityState::Paused);
    assert!(h.tm.task_is_visible(task));
    h.advance(30_000);
    assert!(!h.seq().iter().any(|s| *s == n("stop", a)), "{:?}", h.seq());
    assert_eq!(h.st(a), ActivityState::Paused);
}

#[test]
fn pausing_without_a_task_switch_cannot_enter() {
    // a finishing/pausing activity that was not asked to leave because of a task switch: `supportsEnterPipOnTaskSwitch` is false
    let mut h = H::new().manual();
    h.auto_process = true;
    h.shell_launch(&pip_info("com.video", "Player"));
    let a = h.newest();
    h.resumed(a);
    h.idle(a);
    // a second activity in the same task: `a` pauses, but this is no task switch
    h.launch_from(a, &info("com.video", "Next"), 0);
    assert_eq!(h.st(a), ActivityState::Pausing);
    assert_eq!(h.tm.enter_picture_in_picture_mode(a, PictureInPictureParams::default()), Ok(false));
}

#[test]
fn explicit_enter_while_pausing_with_auto_enter_on_is_refused() {
    // ATMS: "Skip client enterPictureInPictureMode request while pausing, auto-enter-pip is enabled"
    let mut h = H::new().manual();
    h.auto_process = true;
    h.shell_launch(&pip_info("com.video", "Player"));
    let a = h.newest();
    let task = h.task_of(a);
    h.resumed(a);
    h.idle(a);
    h.tm.set_picture_in_picture_params(a, PictureInPictureParams { auto_enter_enabled: Some(false), ..Default::default() }).unwrap();
    h.visible(task, false);
    assert_eq!(h.st(a), ActivityState::Pausing);
    assert_eq!(h.tm.enter_picture_in_picture_mode(a, auto()), Ok(false));
    assert!(!h.tm.task_in_pip(task));
}

#[test]
fn request_picture_in_picture_mode_asks_the_app_or_enters_at_once() {
    let (mut h, a, task) = playing();
    // no auto-enter: EnterPipRequestedItem
    assert!(h.tm.request_picture_in_picture_mode(a));
    h.pump();
    assert!(h.log.iter().any(|e| matches!(e, Effect::EnterPipRequested { token, .. } if *token == a)));
    assert!(!h.tm.task_in_pip(task));
    h.clear();
    // with auto-enter on the system enters directly (`fromClient` false)
    h.tm.set_picture_in_picture_params(a, auto()).unwrap();
    assert!(h.tm.request_picture_in_picture_mode(a));
    h.pump();
    assert!(h.tm.task_in_pip(task));
    assert!(!h.log.iter().any(|e| matches!(e, Effect::EnterPipRequested { .. })));
    // already pinned: false
    assert!(!h.tm.request_picture_in_picture_mode(a));
    // an activity that cannot
    let mut h = H::new();
    h.shell_launch(&info("com.plain", "Main"));
    let p = h.newest();
    assert!(!h.tm.request_picture_in_picture_mode(p));
}

#[test]
fn pip_ui_state_reaches_the_pinned_activity() {
    let (mut h, a, task) = playing();
    h.tm.enter_picture_in_picture_mode(a, PictureInPictureParams::default()).unwrap();
    h.pump();
    h.clear();
    assert!(h.tm.pip_set_stashed(task, true));
    h.pump();
    assert!(h.log.iter().any(|e| matches!(e, Effect::PipUiState { token, stashed: true, transitioning_to_pip: false, .. } if *token == a)));
    assert!(h.tm.pip_stashed(task));
    h.clear();
    h.tm.on_pip_ui_state_changed(false, false);
    h.pump();
    assert!(h.log.iter().any(|e| matches!(e, Effect::PipUiState { token, stashed: false, .. } if *token == a)));
    // nothing pinned: the top standard task gets the entering state
    let (mut h, a, _) = playing();
    h.tm.on_pip_ui_state_changed(false, true);
    h.pump();
    assert!(h.log.iter().any(|e| matches!(e, Effect::PipUiState { token, transitioning_to_pip: true, .. } if *token == a)));
}

// ------------------------------------------------------------------------------------------------ several activities in the task

fn two_in_task() -> (H, ActivityToken, ActivityToken, TaskId) {
    let mut h = H::new();
    let main = info("com.video", "Main");
    let player = pip_info("com.video", "Player");
    h.shell_launch(&main);
    let m = h.newest();
    h.launch_from(m, &player, 0);
    let p = h.newest();
    let t = h.task_of(m);
    assert_eq!(h.task_of(p), t);
    h.clear();
    (h, m, p, t)
}

#[test]
fn the_top_activity_of_a_bigger_task_moves_to_a_new_pinned_task() {
    let (mut h, m, p, t) = two_in_task();
    assert_eq!(h.tm.enter_picture_in_picture_mode(p, ratio(16, 9)), Ok(true));
    h.pump();
    let pt = h.task_of(p);
    assert_ne!(pt, t, "a new root task");
    assert!(h.tm.task_in_pip(pt) && !h.tm.task_in_pip(t));
    assert_eq!(h.tm.pip_last_parent(pt), Some(t));
    assert!(h.log.iter().any(|e| matches!(e, Effect::ActivityMoved { token, from, to } if *token == p && *from == t && *to == pt)));
    // the activity below is revealed and resumed in its own (focused) task
    assert_eq!(h.st(m), ActivityState::Resumed);
    assert_eq!(h.tm.focused_task(), Some(t));
    assert_eq!(h.st(p), ActivityState::Paused);
    assert_eq!(h.tm.task_z_order(), vec![t, pt]);
    assert_eq!(h.stack(t), vec![m]);
    assert_eq!(h.stack(pt), vec![p]);
    // the new task is auto-removed from the recents and is not in them
    assert!(!h.tm.task_in_recents(pt));
}

#[test]
fn the_new_pinned_task_is_announced_before_the_activity_arrives_in_it() {
    // rbwm lays the activity's windows out once, against the PiP bounds: TaskCreated, PipModeChanged, ActivityMoved, then the configuration
    let (mut h, _m, p, _t) = two_in_task();
    h.tm.enter_picture_in_picture_mode(p, ratio(16, 9)).unwrap();
    h.pump();
    let at = |f: &dyn Fn(&Effect) -> bool| h.log.iter().position(|e| f(e)).expect("effect");
    let created = at(&|e| matches!(e, Effect::TaskCreated { .. }));
    let pinned = at(&|e| matches!(e, Effect::PipModeChanged { pinned: true, .. }));
    let moved = at(&|e| matches!(e, Effect::ActivityMoved { .. }));
    let cfg = at(&|e| matches!(e, Effect::ConfigChange { token, .. } if *token == p));
    assert!(created < pinned && pinned < moved && moved < cfg, "{created} {pinned} {moved} {cfg}");
}

#[test]
fn expand_returns_the_activity_to_its_task_and_resumes_it() {
    let (mut h, m, p, t) = two_in_task();
    h.tm.enter_picture_in_picture_mode(p, ratio(16, 9)).unwrap();
    h.pump();
    let pt = h.task_of(p);
    h.clear();
    assert!(h.tm.pip_expand(pt));
    h.pump();
    assert_eq!(h.task_of(p), t);
    assert_eq!(h.stack(t), vec![m, p]);
    assert!(!h.tm.task_exists(pt) || !h.tm.task_attached(pt));
    assert!(h.log.iter().any(|e| matches!(e, Effect::PipModeChanged { task, pinned: false } if *task == pt)));
    assert!(h.log.iter().any(|e| matches!(e, Effect::ActivityUnpinned)));
    // the player gets a configuration with the old windowing mode (onPictureInPictureModeChanged(false)) and resumes on top
    let cfgs = config_effects(&h, p);
    assert_eq!(cfgs.len(), 1);
    assert_ne!(cfgs[0].windowing_mode, PINNED);
    assert_eq!(h.st(p), ActivityState::Resumed);
    assert!(matches!(h.st(m), ActivityState::Paused | ActivityState::Stopping | ActivityState::Stopped), "{:?}", h.st(m));
    assert_eq!(h.tm.focused_task(), Some(t));
    assert_eq!(h.tm.top_resumed_activity(), Some(p));
    assert_eq!(h.tm.pinned_task(), None);
}

#[test]
fn expand_of_a_single_activity_task_restores_its_window() {
    let (mut h, a, task) = playing();
    let original = pip_cfg(&h, task);
    h.tm.enter_picture_in_picture_mode(a, ratio(1, 1)).unwrap();
    h.pump();
    h.clear();
    assert!(h.tm.pip_expand(task));
    h.pump();
    let c = pip_cfg(&h, task);
    assert_eq!(c.windowing_mode, original.windowing_mode);
    assert_eq!(c.bounds, original.bounds);
    assert_eq!(config_effects(&h, a).len(), 1);
    assert_eq!(h.st(a), ActivityState::Resumed);
    assert_eq!(h.tm.focused_task(), Some(task));
    assert_eq!(h.tm.top_resumed_activity(), Some(a));
    assert!(!h.tm.task_in_pip(task));
    // expanding what is not pinned
    assert!(!h.tm.pip_expand(task));
}

#[test]
fn close_finishes_the_pip_activity_and_leaves_the_task_below_alone() {
    let (mut h, m, p, t) = two_in_task();
    h.tm.enter_picture_in_picture_mode(p, PictureInPictureParams::default()).unwrap();
    h.pump();
    let pt = h.task_of(p);
    h.clear();
    assert!(h.tm.pip_close(pt));
    h.pump();
    // finished: the client destroys it (it stops first: `onStop` then `onDestroy` on the client)
    assert!(h.log.iter().any(|e| matches!(e, Effect::Destroy { token, finishing: true, .. } if *token == p)));
    assert!(!h.exists(p));
    assert!(h.log.iter().any(|e| matches!(e, Effect::TaskRemoved { task } if *task == pt)));
    assert!(h.log.iter().any(|e| matches!(e, Effect::ActivityUnpinned)));
    assert!(h.log.iter().any(|e| matches!(e, Effect::PipModeChanged { task, pinned: false } if *task == pt)));
    assert_eq!(h.stack(t), vec![m]);
    assert_eq!(h.st(m), ActivityState::Resumed);
    assert_eq!(h.tm.pinned_task(), None);
    // not pinned: refused
    assert!(!h.tm.pip_close(t));
}

#[test]
fn finishing_the_pip_activity_itself_removes_the_window() {
    let (mut h, a, task) = playing();
    h.tm.enter_picture_in_picture_mode(a, PictureInPictureParams::default()).unwrap();
    h.pump();
    h.clear();
    assert!(h.finish(a));
    assert!(!h.exists(a));
    assert!(!h.tm.task_attached(task));
    assert!(h.log.iter().any(|e| matches!(e, Effect::PipModeChanged { pinned: false, .. })));
    assert_eq!(h.tm.pinned_task(), None);
}

#[test]
fn removing_the_host_task_removes_the_pinned_one() {
    let (mut h, _m, p, t) = two_in_task();
    h.tm.enter_picture_in_picture_mode(p, PictureInPictureParams::default()).unwrap();
    h.pump();
    let pt = h.task_of(p);
    h.clear();
    assert!(h.tm.remove_task(t));
    h.pump();
    assert!(!h.exists(p));
    assert!(!h.tm.task_attached(pt));
    assert_eq!(h.tm.pinned_task(), None);
}

#[test]
fn a_second_pip_replaces_the_first_which_is_removed() {
    let mut h = H::new();
    h.shell_launch(&pip_info("com.one", "Player"));
    let one = h.newest();
    let t1 = h.task_of(one);
    h.tm.enter_picture_in_picture_mode(one, PictureInPictureParams::default()).unwrap();
    h.pump();
    h.shell_launch(&pip_info("com.two", "Player"));
    let two = h.newest();
    let t2 = h.task_of(two);
    h.clear();
    assert_eq!(h.tm.enter_picture_in_picture_mode(two, PictureInPictureParams::default()), Ok(true));
    h.pump();
    assert_eq!(h.tm.pinned_task(), Some(t2));
    assert!(!h.exists(one), "the old one disappears instead of turning to full-screen");
    assert!(!h.tm.task_in_pip(t1));
    assert!(h.log.iter().any(|e| matches!(e, Effect::Destroy { token, finishing: true, .. } if *token == one)));
}

#[test]
fn launch_into_pip_pins_the_new_activity_at_once() {
    let (mut h, m, _p, t) = two_in_task();
    let _ = m;
    let host = h.top_of(t);
    let mut req = StartRequest::new(h.caller_of(host), Intent::for_component(ComponentName::new("com.video", "Mini")), pip_info("com.video", "Mini")).from_activity(host);
    req.options.launch_into_pip = Some(PictureInPictureParams { is_launch_into_pip: Some(true), aspect_ratio: Some(Rational::new(1, 1)), ..Default::default() });
    h.start(req);
    let mini = h.newest();
    let pt = h.task_of(mini);
    assert_ne!(pt, t);
    assert!(h.tm.task_in_pip(pt));
    assert_eq!(h.tm.pip_last_parent(pt), Some(t));
    // the host activity was never paused: it stays the resumed one of its task
    assert_eq!(h.st(host), ActivityState::Resumed);
    assert_eq!(h.tm.focused_task(), Some(t));
    // the new activity launched paused (visible), not resumed, with the pinned configuration
    assert_eq!(h.st(mini), ActivityState::Paused);
    let launch = h.log.iter().find_map(|e| match e {
        Effect::Launch(l) if l.token == mini => Some(l.clone()),
        _ => None,
    });
    let l = launch.expect("launched");
    assert_eq!(l.config.windowing_mode, PINNED);
    assert!(matches!(l.then, FinalState::Pause));
    assert!(h.tm.activity_pip_params(mini).unwrap().is_launch_into_pip());
}

#[test]
fn launch_into_pip_of_an_activity_that_cannot_stays_a_normal_launch() {
    let (mut h, _m, _p, t) = two_in_task();
    let host = h.top_of(t);
    let mut req = StartRequest::new(h.caller_of(host), Intent::for_component(ComponentName::new("com.video", "Plain")), info("com.video", "Plain")).from_activity(host);
    req.options.launch_into_pip = Some(PictureInPictureParams { is_launch_into_pip: Some(true), ..Default::default() });
    h.start(req);
    assert!(h.tm.pinned_task().is_none());
}

// ------------------------------------------------------------------------------------------------ shell queries

#[test]
fn running_tasks_report_the_windowing_mode() {
    let (mut h, a, task) = playing();
    assert_ne!(h.tm.get_tasks(10)[0].windowing_mode, PINNED);
    h.tm.enter_picture_in_picture_mode(a, PictureInPictureParams::default()).unwrap();
    h.pump();
    let ts = h.tm.get_tasks(10);
    assert_eq!(ts[0].task_id, task);
    assert_eq!(ts[0].windowing_mode, PINNED);
    assert!(!ts[0].focused);
}

#[test]
fn should_dock_big_overlays_is_kept_and_reported() {
    let (mut h, a, task) = playing();
    h.tm.enter_picture_in_picture_mode(a, PictureInPictureParams::default()).unwrap();
    h.pump();
    h.clear();
    h.tm.set_should_dock_big_overlays(a, true);
    assert!(h.tm.activity_should_dock_big_overlays(a));
    assert!(h.tm.drain_effects().iter().any(|e| matches!(e, Effect::PipParamsChanged { task: t } if *t == task)));
}

// ------------------------------------------------------------------------------------------------ the size policy (pure)

#[test]
fn size_policy_properties_over_displays_and_aspect_ratios() {
    let cfg = PipConfig::default();
    for (w, h, dpi, insets) in [
        (1080, 2340, 420, [0, 88, 0, 56]),
        (1080, 2340, 420, [0, 0, 0, 0]),
        (2340, 1080, 420, [80, 88, 0, 56]),
        (800, 1280, 213, [0, 24, 0, 48]),
        (1920, 1080, 160, [0, 0, 0, 0]),
        (1024, 1024, 160, [0, 0, 0, 0]),
        (420, 760, 160, [0, 0, 0, 0]),
    ] {
        let d = PipDisplay { bounds: [0, 0, w, h], insets, density_dpi: dpi };
        let mut aspect = 0.42f32;
        while aspect <= 2.39 {
            let spec = PipSizeSpec { cfg: &cfg, display: d };
            let (mw, mh) = spec.max_size(aspect);
            let (dw, dh) = spec.default_size(aspect);
            let (nw, nh) = spec.min_size(aspect);
            assert!(mw > 0 && mh > 0 && dw > 0 && dh > 0 && nw > 0 && nh > 0, "{w}x{h} {aspect}");
            assert!(dw >= nw && dh + 1 >= nh, "default >= min: {w}x{h} a={aspect} default {dw}x{dh} min {nw}x{nh}");
            // aspect preserved to a pixel
            assert!((dw as f32 / dh as f32 - aspect).abs() < 1.5 / dh as f32 + 0.01, "{dw}x{dh} vs {aspect}");
            let b = entry_bounds(&cfg, d, aspect);
            let ib = [insets[0], insets[1], w - insets[2], h - insets[3]];
            if dw <= ib[2] - ib[0] && dh <= ib[3] - ib[1] {
                assert!(b[0] >= ib[0] && b[1] >= ib[1] && b[2] <= ib[2] && b[3] <= ib[3], "{w}x{h} a={aspect}: {b:?} outside {ib:?}");
            }
            aspect += 0.07;
        }
    }
    // invalid ratios fall back to the default one
    let d = PipDisplay { bounds: [0, 0, 1080, 2340], insets: [0; 4], density_dpi: 420 };
    assert_eq!(entry_bounds(&cfg, d, 0.0), entry_bounds(&cfg, d, 1.777_778));
    assert_eq!(entry_bounds(&cfg, d, f32::NAN), entry_bounds(&cfg, d, 1.777_778));
}

#[test]
fn size_policy_hand_computed_for_the_phone() {
    // 1080x2340 @ 420 dpi, insets (0,88,0,56): shorter = min(1080, 2340-144) = 1080; 16:9 is optimised (0.5625..1.7778 range):
    // maxW = round(0.5625*1080 + 1080*(1.77778-0.5625)/(2.77778)) = round(607.5 + 472.4) = 1080 -> min(1080, 1080)
    let cfg = PipConfig::default();
    let d = PipDisplay { bounds: [0, 0, 1080, 2340], insets: [0, 88, 0, 56], density_dpi: 420 };
    let spec = PipSizeSpec { cfg: &cfg, display: d };
    assert_eq!(spec.max_size(16.0 / 9.0), (1080, 608));
    // default 60 % of the width, min 50 % but at least 108dp = 284 px on the short side
    assert_eq!(spec.default_size(16.0 / 9.0), (648, 365));
    assert_eq!(spec.min_size(16.0 / 9.0), (540, 304), "50 % of the max size beats the 108dp floor (284 px)");
    // a portrait 9:16 window: max is 608 wide (the whole shorter edge tall = 1080)
    assert_eq!(spec.max_size(9.0 / 16.0).0, 608);
    assert_eq!(spec.max_size(9.0 / 16.0).1, 1081, "round(608 / 0.5625), as the Shell computes it");
    // corner, 42 px (16 dp) from the edges
    let b = entry_bounds(&cfg, d, 16.0 / 9.0);
    assert_eq!(b, [1080 - 42 - 648, 2340 - 56 - 42 - 365, 1080 - 42, 2340 - 56 - 42]);
}
