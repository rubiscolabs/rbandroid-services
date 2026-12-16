//! Results, forward result, finish variants, navigate up.
mod common;
use common::*;
use rbtask::flags::*;
use rbtask::*;

fn chain() -> (H, ActivityToken, ActivityToken, TaskId) {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.a", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_for_result(ta, &b, 0, Some("w"), 11);
    let tb = h.newest();
    let t = h.task_of(ta);
    h.clear();
    (h, ta, tb, t)
}

#[test]
fn result_is_delivered_when_the_caller_comes_back_from_stopped() {
    let (mut h, ta, tb, _t) = chain();
    let data = Intent::default().with_action("answer");
    h.finish_with(tb, RESULT_OK, Some(data.clone()));
    let r = h.results_sent(ta);
    assert_eq!(r.len(), 1, "one ActivityResult item");
    assert_eq!(r[0].len(), 1);
    assert_eq!(r[0][0].request_code, 11);
    assert_eq!(r[0][0].result_code, RESULT_OK);
    assert_eq!(r[0][0].data, Some(data));
    assert_eq!(r[0][0].caller_uid, info("com.a", "B").uid);
    let seq = h.seq();
    let pos = |s: &str| seq.iter().position(|x| x == s).unwrap();
    assert!(pos(&(n("pause", tb) + "(fin)")) < pos(&n("result", ta)));
    assert!(pos(&n("result", ta)) < pos(&n("resume", ta)));
    assert!(h.tm.pending_results(ta).is_empty());
}

#[test]
fn result_effect_follows_the_pause_of_the_finishing_activity() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.a", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_for_result(ta, &b, 0, None, 3);
    let tb = h.newest();
    // Finishing B: pause(B) first, then A gets its result, then A resumes.
    h.clear();
    h.finish_with(tb, RESULT_OK, None);
    let seq = h.seq();
    let pb = seq.iter().position(|s| *s == n("pause", tb) + "(fin)").unwrap();
    let ra = seq.iter().position(|s| *s == n("result", ta)).unwrap();
    assert!(pb < ra);
}

#[test]
fn finishing_without_set_result_delivers_canceled() {
    let (mut h, ta, tb, _t) = chain();
    h.finish(tb);
    let r = h.results_sent(ta);
    assert_eq!(r[0][0].result_code, RESULT_CANCELED);
    assert!(r[0][0].data.is_none());
}

#[test]
fn back_press_on_an_activity_started_for_result_cancels() {
    let (mut h, ta, tb, _t) = chain();
    h.back(tb);
    let r = h.results_sent(ta);
    assert_eq!(r[0][0].result_code, RESULT_CANCELED);
}

#[test]
fn two_results_are_batched_in_order() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.a", "B");
    let c = info("com.a", "C");
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_for_result(ta, &b, 0, Some("b"), 1);
    let tb = h.newest();
    // A is stopped; make it the result target of C as well by launching for result from A
    // while it is stopped is impossible, so chain: B finishes (result 1 buffered then delivered).
    h.launch_for_result(tb, &c, 0, Some("c"), 2);
    let tc = h.newest();
    h.finish_with(tc, RESULT_OK, None);
    h.finish_with(tb, 7, None);
    let all: Vec<_> = h.log.iter().filter_map(|e| match e {
        Effect::ActivityResult { token, results, .. } => Some((*token, results.clone())),
        _ => None,
    }).collect();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].0, tb);
    assert_eq!(all[0].1[0].request_code, 2);
    assert_eq!(all[1].0, ta);
    assert_eq!(all[1].1[0].result_code, 7);
}

#[test]
fn forward_result_hands_the_result_target_over() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.a", "B");
    let c = info("com.a", "C");
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_for_result(ta, &b, 0, Some("who"), 42);
    let tb = h.newest();
    // B forwards the result to C and finishes itself.
    h.launch_from(tb, &c, FORWARD_RESULT);
    let tc = h.newest();
    h.finish(tb);
    h.clear();
    h.finish_with(tc, RESULT_OK, Some(Intent::default().with_action("fwd")));
    let r = h.results_sent(ta);
    assert_eq!(r.len(), 1);
    assert_eq!((r[0][0].request_code, r[0][0].result_who.as_deref(), r[0][0].result_code), (42, Some("who"), RESULT_OK));
    // B finished earlier without a result for A: it had no result target left, so only one result.
}

#[test]
fn forward_result_with_a_request_code_is_a_conflict() {
    let (mut h, _ta, tb, _t) = chain();
    let c = info("com.a", "C");
    let req = StartRequest::new(h.caller_of(tb), Intent::for_component(c.component.clone()).with_flags(FORWARD_RESULT), c.clone()).for_result(tb, None, 3);
    assert_eq!(h.start(req), start::START_FORWARD_AND_REQUEST_CONFLICT);
}

#[test]
fn start_for_result_in_a_new_task_cancels_immediately() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.b", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    h.clear();
    h.launch_for_result(ta, &b, NEW_TASK, Some("x"), 9);
    let r = h.results_sent(ta);
    assert_eq!(r.len(), 1);
    assert_eq!((r[0][0].request_code, r[0][0].result_code), (9, RESULT_CANCELED));
    let tb = h.newest();
    assert_ne!(h.task_of(tb), h.task_of(ta));
}

#[test]
fn finish_activity_with_task_finishes_the_whole_task() {
    let (mut h, ta, tb, t) = chain();
    let done = h.tm.finish_activity(tb, RESULT_OK, None, finish_task::FINISH_TASK_WITH_ACTIVITY);
    h.pump();
    assert!(done);
    assert!(!h.exists(ta) && !h.exists(tb));
    assert!(!h.tm.task_attached(t));
    assert!(h.tm.task_in_recents(t), "FINISH_TASK_WITH_ACTIVITY keeps it in recents");
}

#[test]
fn finish_and_remove_task_with_root_activity_drops_it_from_recents() {
    let (mut h, ta, _tb, t) = chain();
    let done = h.tm.finish_activity(ta, RESULT_CANCELED, None, finish_task::FINISH_TASK_WITH_ROOT_ACTIVITY);
    h.pump();
    assert!(done);
    assert!(!h.tm.task_exists(t));
    // Non-root activity: only itself.
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.a", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    let t = h.task_of(ta);
    h.tm.finish_activity(tb, RESULT_CANCELED, None, finish_task::FINISH_TASK_WITH_ROOT_ACTIVITY);
    h.pump();
    assert!(h.exists(ta));
    assert_eq!(h.stack(t), vec![ta]);
}

#[test]
fn finish_affinity_finishes_contiguous_same_affinity_activities_below() {
    let mut h = H::new();
    // Task: [A(com.a), X(other), B(com.a), C(com.a)]; C.finishAffinity() finishes C, B and stops at X.
    let a = info("com.a", "A");
    let x = with_affinity(info("com.a", "X"), "other");
    let b = info("com.a", "B");
    let c = info("com.a", "C");
    h.shell_launch(&a);
    let ta = h.newest();
    let t = h.task_of(ta);
    h.launch_from(ta, &x, 0);
    let tx = h.newest();
    h.launch_from(tx, &b, 0);
    let tb = h.newest();
    h.launch_from(tb, &c, 0);
    let tc = h.newest();
    assert_eq!(h.stack(t), vec![ta, tx, tb, tc]);
    assert!(h.tm.finish_activity_affinity(tc));
    h.pump();
    assert_eq!(h.stack(t), vec![ta, tx]);
    assert!(!h.exists(tb) && !h.exists(tc));
    assert_eq!(h.st(tx), ActivityState::Resumed);
}

#[test]
fn finish_affinity_of_the_whole_task_removes_the_task() {
    let (mut h, ta, tb, t) = chain();
    assert!(h.tm.finish_activity_affinity(tb));
    h.pump();
    assert!(!h.exists(ta) && !h.exists(tb));
    assert!(!h.tm.task_attached(t));
}

#[test]
fn finish_sub_activity_finishes_the_ones_started_for_that_request() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.a", "B");
    let c = info("com.a", "C");
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_for_result(ta, &b, 0, Some("one"), 1);
    let tb = h.newest();
    // C is started for result by A too (A is stopped, so use the source A explicitly).
    let req = StartRequest::new(h.caller_of(ta), Intent::for_component(c.component.clone()), c.clone()).for_result(ta, Some("two"), 2);
    h.start(req);
    let tc = h.newest();
    assert_eq!(h.stack(h.task_of(ta)).len(), 3);
    h.tm.finish_sub_activity(ta, Some("one"), 1);
    h.pump();
    assert!(!h.exists(tb));
    assert!(h.exists(tc) && !h.tm.activity_finishing(tc));
}

#[test]
fn navigate_up_to_a_parent_in_the_task_finishes_everything_above_it() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.a", "B");
    let c = info("com.a", "C");
    h.shell_launch(&a);
    let ta = h.newest();
    let t = h.task_of(ta);
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    h.launch_from(tb, &c, 0);
    let tc = h.newest();
    // Up from C to A: B and C finish, a new A (clear top style intent) is started, the old A finishes.
    let dest = Intent::for_component(a.component.clone()).with_flags(CLEAR_TOP);
    let ok = h.tm.navigate_up_to(tc, dest, Some(a.clone()), RESULT_OK, None).unwrap();
    h.pump();
    assert!(ok);
    assert!(!h.exists(tb) && !h.exists(tc));
    let top = h.top_of(t);
    assert_eq!(h.tm.activity_component(top), Some(comp("com.a", "A")));
}

#[test]
fn should_up_recreate_task_depends_on_affinity() {
    let (h, _ta, tb, _t) = chain();
    assert!(!h.tm.should_up_recreate_task(tb, "com.a"));
    assert!(h.tm.should_up_recreate_task(tb, "com.other"));
}

#[test]
fn pending_results_survive_the_death_of_the_caller_and_come_with_its_relaunch() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.b", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_for_result(ta, &b, 0, Some("w"), 21);
    let tb = h.newest();
    // A (stopped, with saved state) is killed by the system while B is up.
    let pid_a = h.pid_of("com.a", a.uid).unwrap();
    h.kill(pid_a);
    assert_eq!(h.st(ta), ActivityState::Destroyed);
    assert!(h.exists(ta));
    h.clear();
    h.finish_with(tb, RESULT_OK, Some(Intent::default().with_action("late")));
    let l = h.log.iter().find_map(|e| match e {
        Effect::Launch(l) if l.token == ta => Some(l.clone()),
        _ => None,
    }).expect("A is relaunched");
    assert_eq!(l.pending_results.len(), 1, "result delivered inside the launch transaction");
    assert_eq!(l.pending_results[0].request_code, 21);
    assert_eq!(l.pending_results[0].result_code, RESULT_OK);
    assert!(l.saved_state.is_some());
    assert!(matches!(l.then, FinalState::Resume { .. }));
}

#[test]
fn caller_removed_before_the_result_is_simply_dropped() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.b", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_for_result(ta, &b, 0, None, 1);
    let tb = h.newest();
    // A is finished explicitly (while covered by B); B later finishes: nothing breaks.
    h.finish(ta);
    assert!(!h.exists(ta));
    h.finish_with(tb, RESULT_OK, None);
    assert!(h.tm.check_invariants().is_ok());
}
