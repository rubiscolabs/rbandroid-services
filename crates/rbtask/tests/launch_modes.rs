//! Launch modes x intent flags (ActivityStarter decision procedure).
mod common;
use common::*;
use rbtask::*;
use rbtask::flags::*;

fn setup_a() -> (H, ActivityInfo, ActivityToken, TaskId) {
    let mut h = H::new();
    let a = info("com.a", "A");
    h.shell_launch(&a);
    let ta = h.newest();
    let t = h.task_of(ta);
    h.clear();
    (h, a, ta, t)
}

#[test]
fn standard_launch_mode_creates_a_new_instance_every_time() {
    let (mut h, a, ta, t) = setup_a();
    assert_eq!(h.launch_from(ta, &a, 0), start::START_SUCCESS);
    let a2 = h.newest();
    assert_ne!(a2, ta);
    assert_eq!(h.stack(t), vec![ta, a2]);
    assert_eq!(h.launch_from(a2, &a, 0), start::START_SUCCESS);
    assert_eq!(h.stack(t).len(), 3);
}

#[test]
fn single_top_on_top_delivers_new_intent_instead_of_new_instance() {
    let mut h = H::new();
    let a = with_mode(info("com.a", "A"), LaunchMode::SingleTop);
    h.shell_launch(&a);
    let ta = h.newest();
    let t = h.task_of(ta);
    h.clear();
    assert_eq!(h.launch_from(ta, &a, 0), start::START_DELIVERED_TO_TOP);
    assert_eq!(h.stack(t), vec![ta]);
    let got = h.intents_sent(ta);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0][0].referrer.as_deref(), Some("com.a"));
    assert_eq!(h.seq(), vec![n("intent", ta)]);
}

#[test]
fn single_top_not_on_top_creates_a_new_instance() {
    let mut h = H::new();
    let a = with_mode(info("com.a", "A"), LaunchMode::SingleTop);
    let b = info("com.a", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    assert_eq!(h.launch_from(tb, &a, 0), start::START_SUCCESS);
    let a2 = h.newest();
    let t = h.task_of(ta);
    assert_eq!(h.stack(t), vec![ta, tb, a2]);
}

#[test]
fn single_top_intent_flag_behaves_like_the_manifest_mode() {
    let (mut h, a, ta, t) = setup_a();
    assert_eq!(h.launch_from(ta, &a, SINGLE_TOP), start::START_DELIVERED_TO_TOP);
    assert_eq!(h.stack(t), vec![ta]);
    assert_eq!(h.intents_sent(ta).len(), 1);
}

#[test]
fn clear_top_on_standard_activity_finishes_it_and_creates_a_fresh_instance() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.a", "B");
    let c = info("com.a", "C");
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    h.launch_from(tb, &c, 0);
    let tc = h.newest();
    let t = h.task_of(ta);
    assert_eq!(h.launch_from(tc, &a, CLEAR_TOP), start::START_SUCCESS);
    let a2 = h.newest();
    assert_eq!(h.stack(t), vec![a2]);
    assert!(!h.exists(ta) && !h.exists(tb) && !h.exists(tc), "old activities destroyed");
    assert_eq!(h.st(a2), ActivityState::Resumed);
}

#[test]
fn clear_top_with_single_top_delivers_to_the_existing_instance() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.a", "B");
    let c = info("com.a", "C");
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    h.launch_from(tb, &c, 0);
    let tc = h.newest();
    let t = h.task_of(ta);
    h.clear();
    assert_eq!(h.launch_from(tc, &a, CLEAR_TOP | SINGLE_TOP), start::START_DELIVERED_TO_TOP);
    assert_eq!(h.stack(t), vec![ta]);
    assert_eq!(h.intents_sent(ta).len(), 1);
    assert_eq!(h.st(ta), ActivityState::Resumed);
    assert!(!h.exists(tb) && !h.exists(tc));
}

#[test]
fn clear_top_on_single_top_mode_activity_delivers_new_intent() {
    let mut h = H::new();
    let a = with_mode(info("com.a", "A"), LaunchMode::SingleTop);
    let b = info("com.a", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    assert_eq!(h.launch_from(tb, &a, CLEAR_TOP), start::START_DELIVERED_TO_TOP);
    let t = h.task_of(ta);
    assert_eq!(h.stack(t), vec![ta]);
    assert_eq!(h.intents_sent(ta).len(), 1);
}

#[test]
fn clear_top_without_existing_instance_just_adds_one() {
    let (mut h, _a, ta, t) = setup_a();
    let b = info("com.a", "B");
    assert_eq!(h.launch_from(ta, &b, CLEAR_TOP), start::START_SUCCESS);
    assert_eq!(h.stack(t).len(), 2);
}

#[test]
fn single_task_launched_inside_the_app_task_clears_above_it_and_delivers() {
    let mut h = H::new();
    let s = with_mode(info("com.a", "S"), LaunchMode::SingleTask);
    let x = info("com.a", "X");
    h.shell_launch(&s);
    let ts = h.newest();
    let t = h.task_of(ts);
    h.launch_from(ts, &x, 0);
    let tx = h.newest();
    h.clear();
    assert_eq!(h.launch_from(tx, &s, 0), start::START_DELIVERED_TO_TOP);
    assert_eq!(h.stack(t), vec![ts]);
    assert_eq!(h.intents_sent(ts).len(), 1);
    assert!(!h.exists(tx));
    assert_eq!(h.st(ts), ActivityState::Resumed);
}

#[test]
fn single_task_started_from_another_task_brings_its_task_to_front() {
    let mut h = H::new();
    let s = with_mode(info("com.s", "S"), LaunchMode::SingleTask);
    let c = info("com.c", "C");
    h.shell_launch(&s);
    let ts = h.newest();
    let t1 = h.task_of(ts);
    h.shell_launch(&c);
    let tc = h.newest();
    let t2 = h.task_of(tc);
    assert_ne!(t1, t2);
    h.visible(t1, false); // the shell put S in the background
    h.clear();
    assert_eq!(h.launch_from(tc, &s, 0), start::START_TASK_TO_FRONT);
    assert_eq!(h.tm.task_z_order().last(), Some(&t1));
    assert_eq!(h.stack(t1), vec![ts]);
    assert_eq!(h.stack(t2), vec![tc]);
    assert_eq!(h.intents_sent(ts).len(), 1);
    assert!(h.has(&format!("front:{t1}")));
    assert_eq!(h.st(ts), ActivityState::Resumed);
}

#[test]
fn single_task_not_running_gets_its_own_task() {
    let mut h = H::new();
    let c = info("com.c", "C");
    let s = with_mode(info("com.c", "S"), LaunchMode::SingleTask);
    h.shell_launch(&c);
    let tc = h.newest();
    // Same affinity, but singleTask forces NEW_TASK: findTask matches the existing task by
    // affinity, so S lands in that task (Android behaviour), on top of C.
    assert_eq!(h.launch_from(tc, &s, 0), start::START_SUCCESS);
    let ts = h.newest();
    assert_eq!(h.task_of(ts), h.task_of(tc));
    // With a different affinity it gets a new task.
    let s2 = with_affinity(with_mode(info("com.c", "S2"), LaunchMode::SingleTask), "other");
    assert_eq!(h.launch_from(ts, &s2, 0), start::START_SUCCESS);
    let ts2 = h.newest();
    assert_ne!(h.task_of(ts2), h.task_of(tc));
    assert_eq!(h.stack(h.task_of(ts2)), vec![ts2]);
}

#[test]
fn single_instance_activity_gets_a_task_of_its_own_and_isolates_what_it_starts() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let si = with_mode(info("com.a", "SI"), LaunchMode::SingleInstance);
    let x = info("com.a", "X");
    h.shell_launch(&a);
    let ta = h.newest();
    let t1 = h.task_of(ta);
    h.launch_from(ta, &si, 0);
    let tsi = h.newest();
    let t2 = h.task_of(tsi);
    assert_ne!(t1, t2);
    assert_eq!(h.stack(t2), vec![tsi]);
    // What the singleInstance activity starts never joins its task.
    assert_eq!(h.launch_from(tsi, &x, 0), start::START_SUCCESS);
    let tx = h.newest();
    assert_eq!(h.task_of(tx), t1, "found by affinity in the app's other task");
    assert_eq!(h.stack(t2), vec![tsi]);
    assert_eq!(h.stack(t1), vec![ta, tx]);
}

#[test]
fn single_instance_second_launch_reuses_the_instance() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let si = with_mode(info("com.a", "SI"), LaunchMode::SingleInstance);
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &si, 0);
    let tsi = h.newest();
    let t2 = h.task_of(tsi);
    // back to A, then ask for SI again: its task is visible (freeform) so it only gets focus.
    h.focus(h.task_of(ta));
    h.clear();
    let code = h.launch_from(ta, &si, 0);
    assert_eq!(code, start::START_DELIVERED_TO_TOP, "wasTopOfVisibleRootTask");
    assert_eq!(h.intents_sent(tsi).len(), 1);
    assert_eq!(h.tm.task_z_order().last(), Some(&t2));
    assert_eq!(h.stack(t2), vec![tsi]);
    // Hidden: now it is a real task-to-front.
    h.focus(h.task_of(ta));
    h.visible(t2, false);
    h.clear();
    assert_eq!(h.launch_from(ta, &si, 0), start::START_TASK_TO_FRONT);
    assert_eq!(h.tm.task_z_order().last(), Some(&t2));
    assert_eq!(h.st(tsi), ActivityState::Resumed);
}

#[test]
fn single_instance_per_task_reuses_task_unless_multiple_task() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let p = with_mode(info("com.a", "P"), LaunchMode::SingleInstancePerTask);
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &p, 0);
    let tp = h.newest();
    let tp_task = h.task_of(tp);
    assert_ne!(tp_task, h.task_of(ta));
    h.focus(h.task_of(ta));
    // Again: reuses the task whose root it is.
    let code = h.launch_from(ta, &p, 0);
    assert!(code == start::START_TASK_TO_FRONT || code == start::START_DELIVERED_TO_TOP);
    assert_eq!(h.intents_sent(tp).len(), 1);
    assert_eq!(h.tm.task_z_order().last(), Some(&tp_task));
    // With MULTIPLE_TASK a second task is created.
    h.focus(h.task_of(ta));
    assert_eq!(h.launch_from(ta, &p, MULTIPLE_TASK), start::START_SUCCESS);
    let p2 = h.newest();
    assert_ne!(h.task_of(p2), tp_task);
    assert_eq!(h.stack(h.task_of(p2)), vec![p2]);
}

#[test]
fn new_task_flag_joins_existing_task_with_the_same_affinity() {
    let (mut h, _a, ta, t) = setup_a();
    let b = info("com.a", "B");
    assert_eq!(h.launch_from(ta, &b, NEW_TASK), start::START_SUCCESS);
    let tb = h.newest();
    assert_eq!(h.task_of(tb), t);
    assert_eq!(h.stack(t), vec![ta, tb]);
}

#[test]
fn new_task_flag_with_a_different_affinity_creates_a_task() {
    let (mut h, _a, ta, t) = setup_a();
    let b = info("com.b", "B");
    assert_eq!(h.launch_from(ta, &b, NEW_TASK), start::START_SUCCESS);
    let tb = h.newest();
    assert_ne!(h.task_of(tb), t);
    assert_eq!(h.tm.task_z_order().last(), Some(&h.task_of(tb)));
    assert!(h.has("task+2"));
}

#[test]
fn new_task_with_multiple_task_always_creates_a_task() {
    let (mut h, _a, ta, t) = setup_a();
    let b = info("com.a", "B");
    assert_eq!(h.launch_from(ta, &b, NEW_TASK | MULTIPLE_TASK), start::START_SUCCESS);
    let tb = h.newest();
    assert_ne!(h.task_of(tb), t);
    assert_eq!(h.launch_from(ta, &b, NEW_TASK | MULTIPLE_TASK), start::START_SUCCESS);
    let tb2 = h.newest();
    assert_ne!(h.task_of(tb2), h.task_of(tb));
}

#[test]
fn launcher_relaunch_of_a_running_app_brings_its_task_to_front() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.b", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    let t1 = h.task_of(ta);
    h.shell_launch(&b);
    let t2 = h.task_of(h.newest());
    h.visible(t1, false);
    h.clear();
    // The shell fires the same MAIN/LAUNCHER intent again.
    assert_eq!(h.shell_launch(&a), start::START_TASK_TO_FRONT);
    assert_eq!(h.stack(t1), vec![ta], "no second instance");
    assert_eq!(h.tm.task_z_order().last(), Some(&t1));
    assert_eq!(h.tm.focused_task(), Some(t1));
    assert!(h.has(&format!("front:{t1}")));
    assert_eq!(h.st(ta), ActivityState::Resumed);
    let _ = t2;
}

#[test]
fn explicit_new_task_launch_with_a_different_intent_adds_an_instance_on_top() {
    let (mut h, a, ta, t) = setup_a();
    // The task was started with MAIN/LAUNCHER; this intent differs, so a new instance goes on top.
    let code = h.launch_ctx(a.uid, "com.a", &a, NEW_TASK);
    assert_eq!(code, start::START_SUCCESS);
    assert_eq!(h.stack(t).len(), 2);
    assert_eq!(h.stack(t)[0], ta);
}

#[test]
fn reorder_to_front_moves_the_existing_instance_and_delivers_new_intent() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.a", "B");
    let c = info("com.a", "C");
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    h.launch_from(tb, &c, 0);
    let tc = h.newest();
    let t = h.task_of(ta);
    h.clear();
    let code = h.launch_from(tc, &a, REORDER_TO_FRONT);
    assert_eq!(code, start::START_DELIVERED_TO_TOP);
    assert_eq!(h.stack(t), vec![tb, tc, ta]);
    assert_eq!(h.intents_sent(ta).len(), 1);
    assert_eq!(h.st(ta), ActivityState::Resumed);
    assert_eq!(h.st(tc), ActivityState::Stopped);
}

#[test]
fn reorder_to_front_without_existing_instance_adds_one() {
    let (mut h, _a, ta, t) = setup_a();
    let b = info("com.a", "B");
    assert_eq!(h.launch_from(ta, &b, REORDER_TO_FRONT), start::START_SUCCESS);
    assert_eq!(h.stack(t).len(), 2);
}

#[test]
fn clear_task_with_new_task_replaces_the_whole_task_content() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.a", "B");
    let x = info("com.a", "X");
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    let t = h.task_of(ta);
    assert_eq!(h.launch_from(tb, &x, NEW_TASK | CLEAR_TASK), start::START_SUCCESS);
    let tx = h.newest();
    assert_eq!(h.stack(t), vec![tx]);
    assert!(!h.exists(ta) && !h.exists(tb));
    assert_eq!(h.st(tx), ActivityState::Resumed);
    assert!(h.tm.task_exists(t), "the task was reused, not removed");
}

#[test]
fn no_history_intent_flag_finishes_the_activity_when_it_is_left() {
    let (mut h, _a, ta, t) = setup_a();
    let b = info("com.a", "B");
    let c = info("com.a", "C");
    h.launch_from(ta, &b, NO_HISTORY);
    let tb = h.newest();
    h.launch_from(tb, &c, 0);
    let tc = h.newest();
    assert!(!h.exists(tb), "noHistory activity is gone once covered");
    assert_eq!(h.stack(t), vec![ta, tc]);
}

#[test]
fn no_history_manifest_flag_behaves_the_same() {
    let (mut h, _a, ta, t) = setup_a();
    let b = with_flags(info("com.a", "B"), info_flags::NO_HISTORY);
    let c = info("com.a", "C");
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    h.launch_from(tb, &c, 0);
    let tc = h.newest();
    assert!(!h.exists(tb));
    assert_eq!(h.stack(t), vec![ta, tc]);
}

#[test]
fn previous_is_top_ignores_the_source_when_looking_for_the_top() {
    let mut h = H::new();
    let a = with_mode(info("com.a", "A"), LaunchMode::SingleTop);
    let b = info("com.a", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    let t = h.task_of(ta);
    h.clear();
    // B starts A (singleTop) pretending B is not there: A below is "the top" and gets the intent.
    let code = h.launch_from(tb, &a, PREVIOUS_IS_TOP);
    assert_eq!(code, start::START_DELIVERED_TO_TOP);
    assert_eq!(h.stack(t), vec![ta, tb]);
    // A is stopped under B: the intent waits for A's next resume (ActivityRecord.addNewIntentLocked).
    assert_eq!(h.intents_sent(ta).len(), 0);
    assert_eq!(h.tm.pending_new_intents(ta).len(), 1);
}

#[test]
fn start_from_a_non_activity_context_is_forced_into_a_task_of_its_own() {
    let mut h = H::new();
    let b = info("com.b", "B");
    // No NEW_TASK flag given: the starter adds it.
    assert_eq!(h.launch_ctx(10_999, "com.svc", &b, 0), start::START_SUCCESS);
    let tb = h.newest();
    assert_eq!(h.stack(h.task_of(tb)), vec![tb]);
    assert!(h.tm.activity_intent(tb).unwrap().flags & NEW_TASK != 0);
}

#[test]
fn only_if_needed_returns_the_intent_to_the_caller_when_the_activity_is_already_there() {
    let (mut h, a, ta, t) = setup_a();
    let mut req = StartRequest::new(h.caller_of(ta), Intent::for_component(a.component.clone()), a.clone()).from_activity(ta);
    req.start_flags = start::START_FLAG_ONLY_IF_NEEDED;
    // Same component as the caller, found by task lookup only with NEW_TASK.
    req.intent.flags |= NEW_TASK;
    let code = h.try_start(req).unwrap();
    assert_eq!(code, start::START_RETURN_INTENT_TO_CALLER);
    assert_eq!(h.stack(t), vec![ta]);
}

#[test]
fn new_document_creates_one_task_per_document_and_reuses_it_for_the_same_data() {
    let mut h = H::new();
    let a = info("com.doc", "Editor");
    h.shell_launch(&info("com.home", "Home"));
    let home = h.newest();
    let d1 = Intent::for_component(a.component.clone()).with_flags(NEW_DOCUMENT).with_data("content://doc/1");
    let d2 = Intent::for_component(a.component.clone()).with_flags(NEW_DOCUMENT).with_data("content://doc/2");
    let mk = |h: &H, i: &Intent| StartRequest::new(h.caller_of(home), i.clone(), a.clone()).from_activity(home);
    let r = mk(&h, &d1);
    h.start(r);
    let e1 = h.newest();
    let r = mk(&h, &d2);
    h.start(r);
    let e2 = h.newest();
    assert_ne!(h.task_of(e1), h.task_of(e2));
    h.focus(h.task_of(home));
    let r = mk(&h, &d1);
    let code = h.start(r);
    assert_eq!(code, start::START_DELIVERED_TO_TOP.max(code).min(start::START_TASK_TO_FRONT.max(code)));
    assert_eq!(h.tm.task_z_order().last(), Some(&h.task_of(e1)));
    assert_eq!(h.stack(h.task_of(e1)), vec![e1], "same document: no third task");
    assert_eq!(h.intents_sent(e1).len(), 1);
}

#[test]
fn document_launch_mode_always_creates_a_new_task_each_time() {
    let mut h = H::new();
    let mut a = info("com.doc", "Editor");
    a.document_launch_mode = DocumentLaunchMode::Always;
    h.shell_launch(&info("com.home", "Home"));
    let home = h.newest();
    let r = StartRequest::new(h.caller_of(home), Intent::for_component(a.component.clone()).with_data("content://doc/1"), a.clone()).from_activity(home);
    h.start(r.clone());
    let e1 = h.newest();
    h.start(r);
    let e2 = h.newest();
    assert_ne!(h.task_of(e1), h.task_of(e2));
}

#[test]
fn unresolved_and_unknown_class_results() {
    let (mut h, a, ta, _t) = setup_a();
    let no_component = StartRequest::new(h.caller_of(ta), Intent::default().with_action("x.Y"), a.clone());
    assert_eq!(h.start(no_component), start::START_INTENT_NOT_RESOLVED);
    let mut missing = StartRequest::new(h.caller_of(ta), Intent::for_component(comp("com.z", "Z")), a.clone());
    missing.info = None;
    assert_eq!(h.start(missing), start::START_CLASS_NOT_FOUND);
}

#[test]
fn failed_start_for_result_cancels_the_pending_result() {
    let (mut h, _a, ta, _t) = setup_a();
    let mut missing = StartRequest::new(h.caller_of(ta), Intent::for_component(comp("com.z", "Z")), info("com.z", "Z")).for_result(ta, Some("w"), 7);
    missing.info = None;
    h.clear();
    assert_eq!(h.start(missing), start::START_CLASS_NOT_FOUND);
    let got = h.results_sent(ta);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0][0].request_code, 7);
    assert_eq!(got[0][0].result_code, RESULT_CANCELED);
    assert_eq!(got[0][0].result_who.as_deref(), Some("w"));
}

#[test]
fn not_exported_activity_of_another_app_is_a_security_exception() {
    let (mut h, _a, ta, t) = setup_a();
    let mut b = info("com.b", "B");
    b.exported = false;
    let req = StartRequest::new(h.caller_of(ta), Intent::for_component(b.component.clone()), b.clone()).from_activity(ta);
    let err = h.try_start(req).unwrap_err();
    assert!(matches!(err, TaskError::Security(ref m) if m.contains("not exported")), "{err:?}");
    assert_eq!(h.stack(t), vec![ta]);
    // The same app may start its own non exported activity.
    let mut own = info("com.a", "Own");
    own.exported = false;
    assert_eq!(h.launch_from(ta, &own, 0), start::START_SUCCESS);
}

#[test]
fn permission_protected_activity_needs_the_permission() {
    struct Deny;
    impl Policy for Deny {
        fn check_permission(&self, p: &str, _pid: i32, uid: i32) -> bool {
            p == "com.b.PERM" && uid == 4242
        }
    }
    let mut h = H::new();
    h.tm = TaskManager::with_policy(TaskManagerConfig::default(), Box::new(Deny));
    let mut b = info("com.b", "B");
    b.permission = Some("com.b.PERM".into());
    let caller = Caller::new(1, 5000, "com.x");
    let req = StartRequest::new(caller, Intent::for_component(b.component.clone()), b.clone());
    assert!(matches!(h.try_start(req), Err(TaskError::Security(m)) if m.contains("requires com.b.PERM")));
    let caller = Caller::new(1, 4242, "com.y");
    let req = StartRequest::new(caller, Intent::for_component(b.component.clone()), b.clone());
    assert_eq!(h.start(req), start::START_SUCCESS);
}

#[test]
fn start_in_background_creates_an_invisible_task_and_launches_nothing() {
    let (mut h, _a, ta, t) = setup_a();
    let b = info("com.b", "B");
    let mut req = StartRequest::new(h.caller_of(ta), Intent::for_component(b.component.clone()).with_flags(NEW_TASK), b.clone());
    req.options.avoid_move_to_front = true;
    h.clear();
    assert_eq!(h.start(req), start::START_SUCCESS);
    let tb = h.newest();
    let t2 = h.task_of(tb);
    assert!(!h.tm.task_is_visible(t2));
    assert_eq!(h.tm.task_z_order().first(), Some(&t2), "created at the bottom");
    assert_eq!(h.tm.focused_task(), Some(t));
    assert_eq!(h.st(tb), ActivityState::Initializing);
    assert_eq!(h.count("proc:"), 0);
    // Showing it launches it.
    h.visible(t2, true);
    assert_eq!(h.st(tb), ActivityState::Resumed);
}

#[test]
fn start_into_an_existing_task_by_id() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.b", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    let t1 = h.task_of(ta);
    h.shell_launch(&b);
    let t2 = h.task_of(h.newest());
    let x = info("com.a", "X");
    let mut req = StartRequest::new(h.caller_of(ta), Intent::for_component(x.component.clone()), x.clone());
    req.options.launch_task_id = Some(t1);
    h.start(req);
    let tx = h.newest();
    assert_eq!(h.task_of(tx), t1);
    assert_eq!(h.tm.focused_task(), Some(t1));
    let _ = t2;
}
