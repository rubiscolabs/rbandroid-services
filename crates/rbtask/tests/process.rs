//! Process requirements, death, crash, restore, launch timeout.
mod common;
use common::*;
use rbtask::*;

#[test]
fn activity_waits_for_its_process_and_launches_when_it_attaches() {
    let mut h = H::new().manual();
    let a = info("com.a", "A");
    h.shell_launch(&a);
    let ta = h.newest();
    assert_eq!(h.take(), vec!["task+1", "proc:com.a"]);
    assert_eq!(h.st(ta), ActivityState::Initializing);
    // A second request while the process is starting does not start another process.
    h.tm.set_focused_task(1);
    h.pump();
    assert!(h.seq().is_empty());
    h.attach("com.a", a.uid);
    h.pump();
    assert!(h.has(&format!("launch#{}(resume)", ta.0)));
    assert_eq!(h.st(ta), ActivityState::Resumed);
}

#[test]
fn only_the_first_launch_in_a_process_carries_the_client_controller() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.a", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &b, 0);
    let flags: Vec<bool> = h.log.iter().filter_map(|e| match e {
        Effect::Launch(l) => Some(l.include_client_controller),
        _ => None,
    }).collect();
    assert_eq!(flags, vec![true, false]);
    assert_eq!(h.count("proc:"), 1, "second activity reuses the running process");
}

#[test]
fn activities_of_different_processes_start_their_own_process() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let mut b = info("com.a", "B");
    b.process_name = "com.a:remote".into();
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &b, 0);
    assert_eq!(h.count("proc:"), 2);
}

#[test]
fn process_start_timeout_finishes_the_waiting_activity_with_a_canceled_result() {
    let mut h = H::new().manual();
    let a = info("com.a", "A");
    let b = info("com.b", "B");
    h.auto_process = true;
    h.shell_launch(&a);
    let ta = h.newest();
    h.resumed(ta);
    h.auto_process = false;
    h.at(1000);
    h.launch_for_result(ta, &b, 0, Some("x"), 4);
    let tb = h.newest();
    assert_eq!(h.count("proc:com.b"), 1);
    h.top_lost(ta);
    h.paused(ta);
    h.at(10_999);
    assert!(h.exists(tb));
    h.at(11_000);
    assert!(!h.exists(tb), "gave up on the process");
    let r = h.results_sent(ta);
    assert_eq!(r.len(), 1);
    assert_eq!(r[0][0].result_code, RESULT_CANCELED);
    assert_eq!(h.st(ta), ActivityState::Resumed);
}

#[test]
fn process_start_failed_does_the_same_immediately() {
    let mut h = H::new().manual();
    let a = info("com.a", "A");
    h.shell_launch(&a);
    let ta = h.newest();
    h.tm.process_start_failed("com.a", a.uid);
    h.pump();
    assert!(!h.exists(ta));
    assert!(!h.tm.task_attached(1));
}

#[test]
fn killed_resumed_activity_without_saved_state_is_removed_and_the_one_below_restarts() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.b", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    let t = h.task_of(ta);
    // B is resumed (it reported resumed -> no saved state); A is stopped with state.
    assert!(h.tm.activity_has_saved_state(ta));
    h.clear();
    let pid_b = h.pid_of("com.b", b.uid).unwrap();
    h.kill(pid_b);
    assert!(!h.exists(tb));
    assert_eq!(h.stack(t), vec![ta]);
    // A (stopped) comes back from its saved state in its still running process.
    assert_eq!(h.st(ta), ActivityState::Resumed);
    assert!(h.seq().contains(&n("resume", ta)));
}

#[test]
fn killed_process_keeps_stopped_activities_and_restarts_them_with_their_saved_state() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.b", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    let t = h.task_of(ta);
    let pid_a = h.pid_of("com.a", a.uid).unwrap();
    h.clear();
    h.kill(pid_a);
    assert!(h.exists(ta), "kept: it had a saved state");
    assert_eq!(h.st(ta), ActivityState::Destroyed);
    assert_eq!(h.stack(t), vec![ta, tb]);
    assert_eq!(h.st(tb), ActivityState::Resumed);
    // Back from B: A needs a new process and gets its saved state.
    h.back(tb);
    let seq = h.seq();
    assert!(seq.contains(&"proc:com.a".to_string()), "{seq:?}");
    let l = h.log.iter().find_map(|e| match e {
        Effect::Launch(l) if l.token == ta => Some(l.clone()),
        _ => None,
    }).expect("relaunch of A");
    assert_eq!(l.saved_state, Some(StateHandle(ta.0)));
    assert_eq!(l.launch_count, 1);
    assert_eq!(h.st(ta), ActivityState::Resumed);
}

#[test]
fn killing_the_only_activity_of_a_task_removes_the_task_but_keeps_it_in_recents() {
    let mut h = H::new();
    let a = info("com.a", "A");
    h.shell_launch(&a);
    let ta = h.newest();
    let t = h.task_of(ta);
    let pid = h.pid_of("com.a", a.uid).unwrap();
    h.kill(pid);
    assert!(!h.exists(ta));
    assert!(!h.tm.task_attached(t));
    assert!(h.tm.task_in_recents(t));
}

#[test]
fn killed_visible_stopped_activity_with_state_is_restarted_when_it_becomes_visible_again() {
    let mut h = H::new();
    let a = info("com.a", "A");
    h.shell_launch(&a);
    let ta = h.newest();
    let t = h.task_of(ta);
    h.visible(t, false);
    h.clear();
    let pid = h.pid_of("com.a", a.uid).unwrap();
    h.kill(pid);
    assert!(h.exists(ta));
    assert_eq!(h.count("proc:"), 0, "nothing is restarted while hidden");
    h.clear();
    h.visible(t, true);
    assert!(h.has("proc:com.a"));
    assert!(h.log.iter().any(|e| matches!(e, Effect::Launch(l) if l.token == ta && l.saved_state.is_some())));
    assert_eq!(h.st(ta), ActivityState::Resumed);
}

#[test]
fn app_death_while_pausing_does_not_block_the_next_activity() {
    let mut h = H::new().manual();
    h.auto_process = true;
    let a = info("com.a", "A");
    let b = info("com.b", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    h.resumed(ta);
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    assert_eq!(h.st(ta), ActivityState::Pausing);
    let pid = h.pid_of("com.a", a.uid).unwrap();
    h.kill(pid);
    assert_eq!(h.st(tb), ActivityState::Resumed);
    assert!(!h.exists(ta), "resumed without saved state: removed");
}

#[test]
fn app_death_while_destroying_removes_the_record() {
    let mut h = H::new().manual();
    h.auto_process = true;
    let a = info("com.a", "A");
    let b = info("com.a", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    h.top_lost(ta);
    h.paused(ta);
    h.stopped(ta);
    h.resumed(tb);
    h.idle(tb);
    h.finish(tb);
    h.top_lost(tb);
    h.paused(tb);
    h.resumed(ta);
    h.idle(ta);
    assert_eq!(h.st(tb), ActivityState::Destroying);
    let pid = h.pid_of("com.a", a.uid).unwrap();
    h.kill(pid);
    assert!(!h.exists(tb));
    assert!(!h.exists(ta) || h.st(ta) == ActivityState::Destroyed);
}

#[test]
fn crash_finishes_the_top_and_the_activity_below_it() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.a", "B");
    let c = info("com.b", "C");
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    h.launch_from(tb, &c, 0);
    let tc = h.newest();
    let t = h.task_of(ta);
    let pid_c = h.pid_of("com.b", c.uid).unwrap();
    h.crash(pid_c);
    assert!(!h.exists(tc));
    // B (below, stopped) is kept; A below it too.
    assert_eq!(h.stack(t), vec![ta, tb]);
    assert_eq!(h.st(tb), ActivityState::Resumed);
}

#[test]
fn crash_of_the_process_of_both_top_and_below_finishes_both() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.a", "B");
    let mut c = info("com.a", "C");
    c.translucent = true;
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    h.launch_from(tb, &c, 0);
    let tc = h.newest();
    // B is paused (visible) under the translucent C; A is stopped.
    assert_eq!(h.st(tb), ActivityState::Paused);
    let pid = h.pid_of("com.a", a.uid).unwrap();
    h.crash(pid);
    assert!(!h.exists(tc));
    assert!(!h.exists(tb), "the one below it that was not yet stopped is finished too");
    // A had a saved state but died with the process: the task is restarted from A? It is kept.
    assert!(h.exists(ta));
}

#[test]
fn restart_loop_guard_removes_an_invisible_activity_launched_too_often() {
    // The app never reports resumed/stopped (so the record keeps "having state" and the launch
    // count is never reset) and dies each time: the third restart gives up.
    let mut h = H::new().manual();
    h.auto_process = true;
    let a = info("com.a", "A");
    h.shell_launch(&a);
    let ta = h.newest();
    let t = h.task_of(ta);
    let mut now = 0;
    for round in 0..3 {
        // (launched, count = round + 1)
        h.visible(t, false);
        now += 1000;
        h.at(now); // pause timeout -> stopping
        let pid = h.pid_of("com.a", a.uid).unwrap();
        h.kill(pid);
        if round < 2 {
            assert!(h.exists(ta), "round {round}: kept");
            h.visible(t, true);
        }
    }
    assert!(!h.exists(ta), "launched more than twice within a minute and invisible: removed");
}

#[test]
fn process_attach_with_another_pid_means_the_old_one_died() {
    let mut h = H::new().manual();
    let a = info("com.a", "A");
    h.shell_launch(&a);
    let ta = h.newest();
    h.attach("com.a", a.uid);
    h.pump();
    h.resumed(ta);
    assert_eq!(h.st(ta), ActivityState::Resumed);
    // A new pid for the same process name: old activities lost their process.
    h.tm.process_attached(9999, "com.a", a.uid, AppThread(9999));
    h.pump();
    assert!(!h.exists(ta), "resumed activity of the dead incarnation is removed");
}

#[test]
fn unknown_pid_death_is_ignored() {
    let mut h = H::new();
    h.tm.process_died(12345);
    h.tm.app_crashed(12345);
    assert!(h.tm.check_invariants().is_ok());
}

fn starting(h: &H) -> Vec<(u64, bool, bool)> {
    h.log
        .iter()
        .filter_map(|e| match e {
            Effect::StartingWindow { token, new_task, process_running, .. } => Some((token.0, *new_task, *process_running)),
            _ => None,
        })
        .collect()
}

/// `ActivityRecord.getStartingWindowType`: a splash screen for an activity that opens a task or whose process is not running; none for one that
/// joins a task on screen in a running process (the window below stays until the new one drew), none for a translucent one.
#[test]
fn starting_windows_for_new_tasks_and_cold_processes_only() {
    let mut h = H::new().manual();
    let a = info("com.a", "A");
    h.shell_launch(&a);
    let ta = h.newest();
    // cold start: a new task and no process yet; the request comes right after `ActivityAdded`
    assert_eq!(starting(&h), vec![(ta.0, true, false)]);
    let (added, req) = (h.log.iter().position(|e| matches!(e, Effect::ActivityAdded { token, .. } if *token == ta)).unwrap(), h.log.iter().position(|e| matches!(e, Effect::StartingWindow { .. })).unwrap());
    assert_eq!(req, added + 1);
    h.attach("com.a", a.uid);
    h.pump();
    assert_eq!(h.st(ta), ActivityState::Resumed);

    // a second activity of the running process in the same task: nothing to cover
    let b = info("com.a", "B");
    h.launch_from(ta, &b, 0);
    assert_eq!(starting(&h).len(), 1, "same task, running process: no starting window");

    // the same process again, in a task of its own: a new task still gets one (nothing of it is on screen)
    let c = info("com.a", "C");
    h.launch_from(h.newest(), &c, rbtask::flags::NEW_TASK | rbtask::flags::MULTIPLE_TASK);
    assert_eq!(starting(&h).len(), 2);
    assert_eq!(*starting(&h).last().unwrap(), (h.newest().0, true, true));

    // another app's activity in an existing task: its process is cold
    let d = info("com.d", "D");
    h.launch_from(h.newest(), &d, 0);
    assert_eq!(starting(&h).len(), 3);
    assert_eq!(*starting(&h).last().unwrap(), (h.newest().0, false, false));

    // a translucent activity never gets one
    let mut t = info("com.t", "T");
    t.translucent = true;
    h.launch_from(h.newest(), &t, 0);
    assert_eq!(starting(&h).len(), 3);
}
