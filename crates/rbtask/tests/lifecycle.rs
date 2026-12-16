//! Lifecycle state machine: sequencing, timeouts, idle, visibility, top resumed, config.
mod common;
use common::*;
use rbtask::flags::*;
use rbtask::*;

fn two_in_one_task() -> (H, ActivityToken, ActivityToken, TaskId) {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.a", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    let t = h.task_of(ta);
    h.clear();
    (h, ta, tb, t)
}

#[test]
fn next_activity_is_not_launched_before_the_previous_one_paused() {
    let mut h = H::new().manual();
    h.auto_process = true;
    let a = info("com.a", "A");
    let b = info("com.a", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    h.resumed(ta);
    h.idle(ta);
    h.clear();
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    // A is told to pause (and loses top-resumed first); B only exists server side.
    assert_eq!(h.take(), vec![n("top", ta) + "-", n("pause", ta)]);
    assert_eq!(h.st(ta), ActivityState::Pausing);
    assert_eq!(h.st(tb), ActivityState::Initializing);
    h.top_lost(ta);
    h.paused(ta);
    // Now B launches (process was already running), A stays visible until B is on screen.
    let seq = h.take();
    assert_eq!(seq[0], format!("launch#{}(resume)", tb.0));
    assert_eq!(h.st(tb), ActivityState::Resumed);
    assert_eq!(h.st(ta), ActivityState::Stopping);
    assert_eq!(seq.last().unwrap(), &n("stop", ta));
}

#[test]
fn pause_timeout_unblocks_the_next_activity_after_500ms() {
    let mut h = H::new().manual();
    h.auto_process = true;
    h.auto_ack = false;
    let a = info("com.a", "A");
    let b = info("com.a", "B");
    h.at(1000);
    h.shell_launch(&a);
    let ta = h.newest();
    h.resumed(ta);
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    assert_eq!(h.st(ta), ActivityState::Pausing);
    h.at(1499);
    assert_eq!(h.st(ta), ActivityState::Pausing);
    assert_eq!(h.st(tb), ActivityState::Initializing);
    h.at(1500);
    assert_eq!(h.st(ta), ActivityState::Stopping, "paused by the timeout, then stopped");
    assert_eq!(h.st(tb), ActivityState::Resumed);
}

#[test]
fn stop_timeout_marks_the_activity_stopped_after_11s() {
    let mut h = H::new().manual();
    h.auto_process = true;
    let (a, b) = (info("com.a", "A"), info("com.a", "B"));
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &b, 0);
    h.top_lost(ta);
    h.paused(ta);
    assert_eq!(h.st(ta), ActivityState::Stopping);
    h.at(10_999);
    assert_eq!(h.st(ta), ActivityState::Stopping);
    h.at(11_000);
    assert_eq!(h.st(ta), ActivityState::Stopped);
}

#[test]
fn destroy_timeout_removes_the_record_after_10s() {
    let mut h = H::new().manual();
    h.auto_process = true;
    let (a, b) = (info("com.a", "A"), info("com.a", "B"));
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    h.top_lost(ta);
    h.paused(ta);
    h.resumed(tb);
    h.idle(tb);
    h.stopped(ta);
    // Finish B: pause ack, A resumes, B destroyed at idle, never acked.
    h.finish(tb);
    h.top_lost(tb);
    h.paused(tb);
    h.resumed(ta);
    h.idle(ta);
    assert_eq!(h.st(tb), ActivityState::Destroying);
    h.advance(9_999);
    assert!(h.exists(tb));
    h.advance(1);
    assert!(!h.exists(tb));
    assert_eq!(h.stack(h.task_of(ta)), vec![ta]);
}

#[test]
fn idle_timeout_destroys_a_finished_activity_when_the_next_one_never_reports_idle() {
    let mut h = H::new().manual();
    h.auto_process = true;
    let (a, b) = (info("com.a", "A"), info("com.a", "B"));
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    h.top_lost(ta);
    h.paused(ta);
    h.stopped(ta);
    h.resumed(tb);
    h.idle(tb);
    h.at(100);
    h.finish(tb);
    h.top_lost(tb);
    h.paused(tb);
    // A is resumed (server side) but never reports idle: B waits in the stopping list.
    assert_eq!(h.st(ta), ActivityState::Resumed);
    assert_eq!(h.st(tb), ActivityState::Stopping);
    h.at(10_099);
    assert_eq!(h.st(tb), ActivityState::Stopping);
    h.at(10_100);
    assert_eq!(h.st(tb), ActivityState::Destroying, "A's idle timeout processed the stopping list");
}

#[test]
fn back_pressed_sequence_matches_android() {
    let (mut h, ta, tb, t) = two_in_one_task();
    h.back(tb);
    assert_eq!(
        h.take(),
        vec![
            n("reqfinish", tb),
            n("top", tb) + "-",
            n("pause", tb) + "(fin)",
            n("resume", ta),
            n("top", ta) + "+",
            n("destroy", tb) + "(fin)",
        ]
    );
    assert_eq!(h.stack(t), vec![ta]);
    assert!(!h.exists(tb));
}

#[test]
fn finishing_the_last_activity_removes_the_task_but_keeps_it_in_recents() {
    let mut h = H::new();
    let a = info("com.a", "A");
    h.shell_launch(&a);
    let ta = h.newest();
    let t = h.task_of(ta);
    h.clear();
    h.finish(ta);
    assert_eq!(h.seq(), vec![n("top", ta) + "-", n("pause", ta) + "(fin)", n("destroy", ta) + "(fin)", format!("task-{t}")]);
    assert!(!h.tm.task_attached(t));
    assert!(h.tm.task_in_recents(t));
    assert_eq!(h.tm.focused_task(), None);
    assert_eq!(h.tm.top_resumed_activity(), None);
}

#[test]
fn finishing_a_covered_activity_destroys_it_without_pausing() {
    let (mut h, ta, tb, t) = two_in_one_task();
    assert_eq!(h.st(ta), ActivityState::Stopped);
    assert!(h.finish(ta));
    assert_eq!(h.seq(), vec![n("destroy", ta) + "(fin)"]);
    assert_eq!(h.stack(t), vec![tb]);
    assert_eq!(h.st(tb), ActivityState::Resumed);
}

#[test]
fn new_intent_to_resumed_top_activity_is_immediate() {
    let mut h = H::new();
    let a = with_mode(info("com.a", "A"), LaunchMode::SingleTop);
    h.shell_launch(&a);
    let ta = h.newest();
    h.clear();
    h.launch_ctx(a.uid, "com.a", &a, NEW_TASK | SINGLE_TOP);
    let got = h.log.iter().find_map(|e| match e {
        Effect::NewIntent { token, resume, intents, .. } => Some((*token, *resume, intents.len())),
        _ => None,
    });
    assert_eq!(got, Some((ta, true, 1)));
}

#[test]
fn results_then_new_intents_then_resume_when_a_stopped_activity_comes_back() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.a", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_for_result(ta, &b, 0, Some("who"), 5);
    let tb = h.newest();
    assert_eq!(h.st(ta), ActivityState::Stopped);
    h.finish_with(tb, RESULT_OK, Some(Intent::default().with_action("res")));
    // Deliver order for a resumed-from-stopped activity: results, new intents, resume.
    let results = h.results_sent(ta);
    let seq = h.take();
    let ia = seq.iter().position(|s| *s == n("result", ta)).expect("result");
    let ir = seq.iter().position(|s| *s == n("resume", ta)).expect("resume");
    assert!(ia < ir, "{seq:?}");
    let r = &results[0][0];
    assert_eq!((r.request_code, r.result_code, r.result_who.as_deref()), (5, RESULT_OK, Some("who")));
}

#[test]
fn hiding_a_task_pauses_then_stops_and_showing_it_resumes() {
    let mut h = H::new();
    let a = info("com.a", "A");
    h.shell_launch(&a);
    let ta = h.newest();
    let t = h.task_of(ta);
    h.clear();
    h.visible(t, false);
    assert_eq!(h.take(), vec![n("top", ta) + "-", n("pause", ta), n("stop", ta)]);
    assert_eq!(h.st(ta), ActivityState::Stopped);
    assert!(!h.tm.activity_visible_requested(ta));
    h.visible(t, true);
    assert_eq!(h.take(), vec![n("resume", ta), n("top", ta) + "+"]);
    assert_eq!(h.st(ta), ActivityState::Resumed);
}

#[test]
fn translucent_top_keeps_the_activity_below_visible_but_paused() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let mut b = info("com.a", "B");
    b.translucent = true;
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    assert_eq!(h.st(tb), ActivityState::Resumed);
    assert_eq!(h.st(ta), ActivityState::Paused, "paused, not stopped");
    assert!(h.tm.activity_visible_requested(ta));
    assert!(!h.has(&n("stop", ta)));
    // An opaque activity on top of the translucent one hides both.
    let c = info("com.a", "C");
    h.launch_from(tb, &c, 0);
    let tc = h.newest();
    assert_eq!(h.st(tb), ActivityState::Stopped);
    assert_eq!(h.st(ta), ActivityState::Stopped);
    assert_eq!(h.st(tc), ActivityState::Resumed);
}

#[test]
fn showing_a_task_with_a_translucent_top_restarts_the_activity_below() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let mut b = info("com.a", "B");
    b.translucent = true;
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    let t = h.task_of(ta);
    h.visible(t, false);
    assert_eq!(h.st(ta), ActivityState::Stopped);
    assert_eq!(h.st(tb), ActivityState::Stopped);
    h.clear();
    h.visible(t, true);
    assert_eq!(h.st(tb), ActivityState::Resumed);
    assert_eq!(h.st(ta), ActivityState::Started);
    assert!(h.has(&n("start", ta)));
}

#[test]
fn top_resumed_handoff_waits_for_the_previous_ack() {
    let mut h = H::new().manual();
    h.auto_process = true;
    let (a, b) = (info("com.a", "A"), info("com.b", "B"));
    h.shell_launch(&a);
    let ta = h.newest();
    h.resumed(ta);
    h.shell_launch(&b);
    let tb = h.newest();
    h.resumed(tb);
    h.top_lost(ta);
    // Two tasks, both visible: both resumed, but focus is B's.
    assert_eq!(h.st(ta), ActivityState::Resumed);
    assert_eq!(h.st(tb), ActivityState::Resumed);
    assert_eq!(h.tm.top_resumed_activity(), Some(tb));
    h.clear();
    h.focus(h.task_of(ta));
    // A is top; B must release first.
    assert_eq!(h.take(), vec![format!("front:{}", h.task_of(ta)), n("top", tb) + "-"]);
    assert_eq!(h.tm.top_resumed_activity(), Some(ta));
    h.top_lost(tb);
    assert_eq!(h.take(), vec![n("top", ta) + "+"]);
}

#[test]
fn top_resumed_loss_times_out_after_500ms() {
    let mut h = H::new().manual();
    h.auto_process = true;
    let (a, b) = (info("com.a", "A"), info("com.b", "B"));
    h.at(10);
    h.shell_launch(&a);
    let ta = h.newest();
    h.resumed(ta);
    h.shell_launch(&b);
    let tb = h.newest();
    h.resumed(tb);
    h.top_lost(ta);
    h.clear();
    h.focus(h.task_of(ta));
    assert_eq!(h.take(), vec![format!("front:{}", h.task_of(ta)), n("top", tb) + "-"]);
    h.at(509);
    assert!(h.seq().is_empty());
    h.at(510);
    assert_eq!(h.take(), vec![n("top", ta) + "+"]);
}

#[test]
fn many_visible_tasks_each_have_a_resumed_top_and_exactly_one_is_top_resumed() {
    let mut h = H::new();
    let mut tops = vec![];
    for i in 0..5 {
        let a = info(&format!("com.app{i}"), "Main");
        h.shell_launch(&a);
        tops.push(h.newest());
    }
    for t in &tops {
        assert_eq!(h.st(*t), ActivityState::Resumed);
    }
    assert_eq!(h.tm.top_resumed_activity(), Some(*tops.last().unwrap()));
    let tasks = h.tm.task_z_order();
    h.focus(tasks[1]);
    assert_eq!(h.tm.top_resumed_activity(), Some(tops[1]));
    assert_eq!(h.tm.focused_task(), Some(tasks[1]));
    // Hide the focused one: focus falls back to the next visible task in z-order.
    h.visible(tasks[1], false);
    assert_eq!(h.st(tops[1]), ActivityState::Stopped);
    assert_eq!(h.tm.focused_task(), Some(*tasks.last().unwrap()).filter(|t| *t != tasks[1]).or(h.tm.focused_task()));
    assert_ne!(h.tm.top_resumed_activity(), Some(tops[1]));
    assert!(h.tm.top_resumed_activity().is_some());
}

#[test]
fn user_leaving_is_reported_on_pause_unless_no_user_action_or_finishing() {
    let (mut h, ta, tb, _t) = two_in_one_task();
    let c = info("com.a", "C");
    h.clear();
    h.launch_from(tb, &c, 0);
    let ul = h.log.iter().find_map(|e| match e {
        Effect::Pause { token, user_leaving, .. } if *token == tb => Some(*user_leaving),
        _ => None,
    });
    assert_eq!(ul, Some(true));
    let tc = h.newest();
    h.clear();
    h.launch_from(tc, &c, NO_USER_ACTION);
    let ul = h.log.iter().find_map(|e| match e {
        Effect::Pause { token, user_leaving, .. } if *token == tc => Some(*user_leaving),
        _ => None,
    });
    assert_eq!(ul, Some(false));
    let td = h.newest();
    h.clear();
    h.finish(td);
    let ul = h.log.iter().find_map(|e| match e {
        Effect::Pause { token, user_leaving, .. } if *token == td => Some(*user_leaving),
        _ => None,
    });
    assert_eq!(ul, Some(false));
    let _ = ta;
}

#[test]
fn stopping_more_than_three_activities_forces_an_immediate_idle() {
    // 5 tasks, hide them all at once: the stopping list overflows and everything stops without
    // waiting for any idle report.
    let mut h = H::new();
    let mut tasks = vec![];
    for i in 0..5 {
        h.shell_launch(&info(&format!("com.app{i}"), "Main"));
        tasks.push(h.task_of(h.newest()));
    }
    h.clear();
    for t in &tasks {
        h.visible(*t, false);
    }
    assert_eq!(h.count("stop#"), 5);
}

#[test]
fn resume_while_pausing_flag_does_not_wait_for_the_pause_ack() {
    let mut h = H::new().manual();
    h.auto_process = true;
    let a = info("com.a", "A");
    let mut b = info("com.a", "B");
    b.flags |= info_flags::RESUME_WHILE_PAUSING;
    h.shell_launch(&a);
    let ta = h.newest();
    h.resumed(ta);
    h.clear();
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    assert_eq!(h.st(tb), ActivityState::Resumed, "B resumed without waiting for A's pause ack");
    assert!(h.log.iter().any(|e| matches!(e, Effect::Pause { pause_immediately: true, .. })));
}

#[test]
fn activity_stopped_keeps_the_saved_state_and_launch_count_resets() {
    let (mut h, ta, _tb, _t) = two_in_one_task();
    assert!(h.tm.activity_has_saved_state(ta));
    // Resume clears the saved state (client reports resumed).
    h.tm.activity_resumed(ta);
    assert!(!h.tm.activity_has_saved_state(ta));
}

#[test]
fn config_change_handled_by_the_activity_is_a_config_item_otherwise_a_relaunch() {
    let mut h = H::new();
    let mut a = info("com.a", "A");
    a.config_changes = config_bits::SCREEN_SIZE | config_bits::SMALLEST_SCREEN_SIZE | config_bits::ORIENTATION | config_bits::SCREEN_LAYOUT;
    let b = info("com.b", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    h.shell_launch(&b);
    let tb = h.newest();
    h.clear();
    let mut cfg = Configuration::default();
    cfg.screen_width_dp = 800;
    cfg.screen_height_dp = 500;
    cfg.bounds = [0, 0, 1600, 1000];
    h.tm.set_task_configuration(h.task_of(ta), cfg.clone());
    h.tm.set_task_configuration(h.task_of(tb), cfg.clone());
    h.pump();
    assert!(h.has(&n("config", ta)));
    assert!(h.has(&n("relaunch", tb)));
    assert!(!h.has(&n("relaunch", ta)));
    assert_eq!(h.st(tb), ActivityState::Resumed);
    // Locale is not handled by A either.
    let mut cfg2 = cfg.clone();
    cfg2.locale = "fr-FR".into();
    h.clear();
    h.tm.set_default_configuration(cfg2);
    h.pump();
    assert!(h.has(&n("relaunch", ta)) && h.has(&n("relaunch", tb)));
}

#[test]
fn stopped_activity_is_relaunched_on_resume_if_the_configuration_changed_meanwhile() {
    let mut h = H::new();
    let a = info("com.a", "A");
    h.shell_launch(&a);
    let ta = h.newest();
    let t = h.task_of(ta);
    h.visible(t, false);
    let mut cfg = Configuration::default();
    cfg.screen_width_dp = 1000;
    h.tm.set_task_configuration(t, cfg);
    h.pump();
    h.clear();
    h.visible(t, true);
    assert_eq!(h.take(), vec![n("relaunch", ta), n("top", ta) + "+"]);
}

#[test]
fn release_activity_instance_only_for_stopped_saved_invisible_activities() {
    let (mut h, ta, tb, _t) = two_in_one_task();
    assert!(!h.tm.release_activity_instance(tb), "resumed");
    h.clear();
    assert!(h.tm.release_activity_instance(ta));
    h.pump();
    assert_eq!(h.seq(), vec![n("destroy", ta)]);
    assert_eq!(h.st(ta), ActivityState::Destroyed);
    assert!(h.exists(ta), "the record stays in the task");
    // Back press: A is restarted from its saved state.
    h.back(tb);
    assert!(h.log.iter().any(|e| matches!(e, Effect::Launch(l) if l.token == ta && l.saved_state.is_some())));
}

#[test]
fn queries_about_the_activity() {
    let (mut h, ta, tb, t) = two_in_one_task();
    assert!(h.tm.is_top_of_task(tb) && !h.tm.is_top_of_task(ta));
    assert_eq!(h.tm.get_task_for_activity(ta, true), t);
    assert_eq!(h.tm.get_task_for_activity(tb, true), INVALID_TASK_ID);
    assert_eq!(h.tm.get_task_for_activity(tb, false), t);
    assert_eq!(h.tm.get_activity_token_below(tb), Some(ta));
    assert!(h.tm.will_activity_be_visible(tb));
    assert!(!h.tm.will_activity_be_visible(ta));
    assert_eq!(h.tm.get_launched_from_package(tb).as_deref(), Some("com.a"));
    assert_eq!(h.tm.get_launched_from_uid(ta), SYSTEM_UID);
    h.launch_for_result(tb, &info("com.a", "C"), 0, None, 1);
    let tc = h.newest();
    assert_eq!(h.tm.get_calling_activity(tc), Some(comp("com.a", "B")));
    assert_eq!(h.tm.get_calling_package(tc).as_deref(), Some("com.a"));
}

#[test]
fn killing_the_top_resumed_process_clears_top_resumed_and_hands_focus_over() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.b", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    h.shell_launch(&b);
    let tb = h.newest();
    assert_eq!(h.tm.top_resumed_activity(), Some(tb));
    let pid = h.pid_of("com.b", b.uid).unwrap();
    h.kill(pid);
    assert!(!h.exists(tb));
    assert_eq!(h.tm.top_resumed_activity(), Some(ta));
    assert_eq!(h.tm.focused_task(), Some(h.task_of(ta)));
}

#[test]
fn two_tasks_can_both_be_resumed_but_a_task_never_has_two_resumed_activities() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.a", "B");
    let c = info("com.c", "C");
    h.shell_launch(&a);
    let ta = h.newest();
    h.shell_launch(&c);
    let tc = h.newest();
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    assert_eq!(h.st(tc), ActivityState::Resumed);
    assert_eq!(h.st(tb), ActivityState::Resumed);
    assert_eq!(h.st(ta), ActivityState::Stopped);
    // A's task was visible but unfocused: starting B in it does not steal the focus
    // (MOVE_TO_FRONT_AVOID_VISIBLE_MULTI_WINDOW).
    assert_eq!(h.tm.focused_task(), Some(h.task_of(tc)));
    assert_eq!(h.tm.top_resumed_activity(), Some(tc));
}

#[test]
fn walking_back_through_a_deep_stack_resumes_each_activity_in_turn() {
    let mut h = H::new();
    let names = ["A", "B", "C", "D", "E"];
    h.shell_launch(&info("com.a", "A"));
    let mut acts = vec![h.newest()];
    for c in &names[1..] {
        h.launch_from(*acts.last().unwrap(), &info("com.a", c), 0);
        acts.push(h.newest());
    }
    let t = h.task_of(acts[0]);
    assert_eq!(h.stack(t), acts);
    for i in (1..acts.len()).rev() {
        assert_eq!(h.st(acts[i]), ActivityState::Resumed);
        assert_eq!(h.st(acts[i - 1]), ActivityState::Stopped);
        h.back(acts[i]);
        assert!(!h.exists(acts[i]), "{} destroyed", names[i]);
        assert_eq!(h.st(acts[i - 1]), ActivityState::Resumed);
        assert_eq!(h.tm.top_resumed_activity(), Some(acts[i - 1]));
        assert_eq!(h.stack(t), acts[..i].to_vec());
    }
    // The root was started by the shell: back now hides the task, it does not finish it.
    h.back(acts[0]);
    assert!(h.exists(acts[0]));
    assert!(!h.tm.task_is_visible(t));
}

#[test]
fn requested_orientation_is_stored_and_reported_to_the_shell() {
    let mut h = H::new();
    let a = info("com.a", "A");
    h.shell_launch(&a);
    let ta = h.newest();
    assert_eq!(h.tm.get_requested_orientation(ta), orientation::UNSPECIFIED);
    h.clear();
    h.tm.set_requested_orientation(ta, orientation::LANDSCAPE);
    h.pump();
    assert_eq!(h.tm.get_requested_orientation(ta), orientation::LANDSCAPE);
    assert!(h.log.iter().any(|e| matches!(e, Effect::TaskChanged { .. })));
}

#[test]
fn effects_are_handed_to_a_host_in_order() {
    let mut h = H::new().manual();
    h.shell_launch(&info("com.a", "A"));
    let mut host = RecordingHost::default();
    h.tm.flush(&mut host);
    assert!(host.effects.is_empty(), "already drained by the harness");
    let mut tm = TaskManager::new(TaskManagerConfig::default());
    let a = info("com.a", "A");
    tm.start_activity(StartRequest::new(Caller::system(), Intent::main_launcher(a.component.clone()), a.clone())).unwrap();
    tm.flush(&mut host);
    assert!(matches!(host.effects[0], Effect::TaskCreated { .. }));
    assert!(host.effects.iter().any(|e| matches!(e, Effect::StartProcess { .. })));
    assert_eq!(tm.next_deadline(), Some(timeouts::LAUNCH_TIMEOUT));
}
