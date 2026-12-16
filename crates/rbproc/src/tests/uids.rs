//! UidRecord / UidObserver / idle / background-check scenarios.

use super::common::*;
use crate::*;

fn uid_events(w: &World, uid: Uid) -> Vec<UidChange> {
    uid_changes(&w.log).into_iter().filter(|u| u.uid == uid).collect()
}

#[test]
fn first_foreground_state_reports_uncached_and_proc_state() {
    let mut w = World::new();
    let a = w.boot(&w.app("u.a", 11200));
    let evs = uid_events(&w, 11200);
    // the new uid starts as a cached (empty) uid
    let first_ev = &evs[0];
    assert_ne!(first_ev.change & UID_CHANGE_CACHED, 0);
    assert_ne!(first_ev.change & UID_CHANGE_PROCSTATE, 0);
    assert_eq!(first_ev.proc_state, PROCESS_STATE_CACHED_EMPTY);
    w.log.clear();
    w.top(Some(a.proc));
    // (`top()` is two operations: the activity becomes visible, then it becomes the top app)
    let evs = uid_events(&w, 11200);
    let e = evs.last().unwrap();
    let union = evs.iter().fold(0, |a, e| a | e.change);
    assert_eq!(e.proc_state, PROCESS_STATE_TOP);
    for bit in [UID_CHANGE_UNCACHED, UID_CHANGE_PROCSTATE, UID_CHANGE_CAPABILITY, UID_CHANGE_PROCADJ] {
        assert_ne!(union & bit, 0, "bit {:#x} in {:#x}", bit, union);
    }
    assert_eq!(evs[1].change, UID_CHANGE_PROCADJ, "becoming top after being visible only changes the adj");
    assert_eq!(union & UID_CHANGE_CACHED, 0);
    assert_ne!(e.capability & PROCESS_CAPABILITY_BFSL, 0);
    assert!(w.pm.is_uid_active(11200));
    assert_eq!(w.pm.uid_proc_state(11200), PROCESS_STATE_TOP);
    assert_eq!(w.pm.uid_capabilities(11200) & PROCESS_CAPABILITY_BFSL, PROCESS_CAPABILITY_BFSL);
}

#[test]
fn uid_state_is_the_best_state_of_its_processes() {
    let mut w = World::new();
    let main = w.app("u.b", 11201);
    let mut remote = w.app("u.b", 11201);
    remote.process_name = "u.b:remote".into();
    let p1 = w.boot(&main);
    let p2 = w.boot(&remote);
    assert_eq!(w.pm.uid_proc_state(11201), PROCESS_STATE_CACHED_EMPTY);
    w.pm.set_receiving_broadcast(w.t, p2.proc, Some(SCHED_GROUP_DEFAULT));
    w.fx();
    assert_eq!(w.pm.uid_proc_state(11201), PROCESS_STATE_RECEIVER);
    w.top(Some(p1.proc));
    assert_eq!(w.pm.uid_proc_state(11201), PROCESS_STATE_TOP);
    // one process dying keeps the uid; the last one removes it
    w.pm.process_died(w.t, p2.pid);
    w.fx();
    assert!(w.pm.uid_record(11201).is_some());
    w.pm.process_died(w.t, p1.pid);
    w.fx();
    assert!(w.pm.uid_record(11201).is_none());
    assert_eq!(w.pm.uid_proc_state(11201), PROCESS_STATE_NONEXISTENT);
}

#[test]
fn background_uid_turns_idle_after_the_settle_time_and_active_again_in_the_foreground() {
    let mut w = World::new();
    let a = w.boot(&w.app("u.c", 11202));
    assert!(w.pm.is_uid_active(11202));
    w.log.clear();
    assert!(w.advance(59_999).iter().all(|e| !matches!(e, Effect::UidChanged(_))));
    let fx = w.advance(1);
    let evs = uid_changes(&fx);
    assert_eq!(evs.len(), 1);
    assert_eq!(evs[0].change, UID_CHANGE_IDLE | UID_CHANGE_PROCSTATE);
    assert!(!w.pm.is_uid_active(11202));
    assert!(w.pm.uid_record(11202).unwrap().idle);
    // coming back to the foreground
    w.log.clear();
    w.top(Some(a.proc));
    let evs = uid_events(&w, 11202);
    let union = evs.iter().fold(0, |a, e| a | e.change);
    assert_ne!(union & UID_CHANGE_ACTIVE, 0);
    assert_ne!(union & UID_CHANGE_UNCACHED, 0);
    assert!(w.pm.is_uid_active(11202));
    assert!(!w.pm.uid_record(11202).unwrap().idle);
    assert_eq!(w.pm.uid_record(11202).unwrap().last_background_time, 0);
}

#[test]
fn allowlisted_uids_never_go_idle() {
    let mut w = World::new();
    w.boot(&w.app("u.d", 11203));
    w.pm.set_uid_allowlisted(w.t, 11203, true);
    w.fx();
    w.advance(120_000);
    assert!(w.pm.is_uid_active(11203));
}

#[test]
fn idle_check_is_rescheduled_for_uids_that_went_background_later() {
    let mut w = World::new();
    let a = w.boot(&w.app("u.e", 11204));
    let b = w.boot(&w.app("u.f", 11205));
    w.top(Some(a.proc));
    w.top(Some(b.proc)); // a goes to background now
    w.activity_state(a.proc, |s| s.visible = false);
    w.advance(30_000);
    // 11205 was never background; 11204 left the foreground 30 s ago
    w.top(Some(a.proc));
    w.pm.set_top_app(w.t, Some(b.proc));
    w.fx();
    w.activity_state(a.proc, |s| s.visible = false);
    let fx = w.advance(61_000);
    assert!(uid_changes(&fx).iter().any(|u| u.uid == 11204 && u.change & UID_CHANGE_IDLE != 0));
    assert!(!uid_changes(&fx).iter().any(|u| u.uid == 11205 && u.change & UID_CHANGE_IDLE != 0));
}

#[test]
fn cached_to_uncached_and_back_for_a_receiver() {
    let mut w = World::new();
    let a = w.boot(&w.app("u.g", 11206));
    w.log.clear();
    w.pm.set_receiving_broadcast(w.t, a.proc, Some(SCHED_GROUP_DEFAULT));
    w.fx();
    let evs = uid_events(&w, 11206);
    assert_eq!(evs.len(), 1);
    assert_ne!(evs[0].change & UID_CHANGE_UNCACHED, 0);
    assert_eq!(evs[0].proc_state, PROCESS_STATE_RECEIVER);
    w.log.clear();
    w.pm.set_receiving_broadcast(w.t, a.proc, None);
    w.fx();
    let evs = uid_events(&w, 11206);
    assert_eq!(evs.len(), 1);
    assert_ne!(evs[0].change & UID_CHANGE_CACHED, 0);
}

#[test]
fn state_changes_within_the_same_cached_class_report_only_the_proc_state() {
    let mut w = World::new();
    let a = w.boot(&w.app("u.h", 11207));
    w.log.clear();
    w.activity_state(a.proc, |s| s.has_activities = true); // CACHED_EMPTY -> CACHED_ACTIVITY
    let evs = uid_events(&w, 11207);
    assert_eq!(evs.len(), 1);
    assert_eq!(evs[0].change & (UID_CHANGE_CACHED | UID_CHANGE_UNCACHED), 0);
    assert_ne!(evs[0].change & UID_CHANGE_PROCSTATE, 0);
}

#[test]
fn nothing_is_reported_when_nothing_changed() {
    let mut w = World::new();
    let a = w.boot(&w.app("u.i", 11208));
    w.top(Some(a.proc));
    w.log.clear();
    w.pm.touch(w.t, a.proc);
    w.fx();
    assert!(uid_changes(&w.log).is_empty());
}

#[test]
fn app_start_mode_table() {
    let mut w = World::new();
    let active = w.boot(&w.app("u.j", 11209));
    w.top(Some(active.proc));
    let pm = &w.pm;
    // active uid: always normal
    assert_eq!(pm.app_start_mode(11209, "u.j", 36, -1, false, false, false), APP_START_MODE_NORMAL);
    // unknown uid, O+ target: rigid delay
    assert_eq!(pm.app_start_mode(11300, "u.k", 36, -1, false, false, false), APP_START_MODE_DELAYED_RIGID);
    // pre-O target with RUN_IN_BACKGROUND allowed: normal
    assert_eq!(pm.app_start_mode(11300, "u.k", 23, -1, false, false, false), APP_START_MODE_NORMAL);
    // always_restrict applies the app-op check even to active uids
    assert_eq!(pm.app_start_mode(11209, "u.j", 36, -1, true, false, false), APP_START_MODE_DELAYED_RIGID);
    // disabled_only: just the ephemeral check
    assert_eq!(pm.app_start_mode(11300, "u.k", 36, -1, false, true, false), APP_START_MODE_NORMAL);
    // forced standby on an active uid
    assert_eq!(pm.app_start_mode(11209, "u.j", 36, -1, false, false, true), APP_START_MODE_DELAYED_RIGID);
    // pending top uid wins
    let mut w2 = World::new();
    w2.pm.set_pending_top_uid(w2.t, 11301, true);
    assert_eq!(w2.pm.app_start_mode(11301, "u.l", 36, -1, true, false, true), APP_START_MODE_NORMAL);
}

#[test]
fn ephemeral_apps_are_never_allowed_to_run_in_the_background() {
    let mut w = World::new();
    let mut app = w.app("u.m", 11210);
    app.is_instant_app = true;
    let b = w.boot(&app);
    w.advance(61_000);
    assert!(w.pm.uid_record(11210).unwrap().idle);
    assert_eq!(w.pm.app_start_mode(11210, "u.m", 36, -1, false, true, false), APP_START_MODE_DISABLED);
    let _ = b;
}

#[test]
fn importance_table() {
    assert_eq!(proc_state_to_importance(PROCESS_STATE_TOP), IMPORTANCE_FOREGROUND);
    assert_eq!(proc_state_to_importance(PROCESS_STATE_FOREGROUND_SERVICE), IMPORTANCE_FOREGROUND_SERVICE);
    assert_eq!(proc_state_to_importance(PROCESS_STATE_IMPORTANT_FOREGROUND), IMPORTANCE_VISIBLE);
    assert_eq!(proc_state_to_importance(PROCESS_STATE_TRANSIENT_BACKGROUND), IMPORTANCE_PERCEPTIBLE);
    assert_eq!(proc_state_to_importance(PROCESS_STATE_SERVICE), IMPORTANCE_SERVICE);
    assert_eq!(proc_state_to_importance(PROCESS_STATE_TOP_SLEEPING), IMPORTANCE_TOP_SLEEPING);
    assert_eq!(proc_state_to_importance(PROCESS_STATE_HEAVY_WEIGHT), IMPORTANCE_CANT_SAVE_STATE);
    assert_eq!(proc_state_to_importance(PROCESS_STATE_HOME), IMPORTANCE_CACHED);
    assert_eq!(proc_state_to_importance(PROCESS_STATE_NONEXISTENT), IMPORTANCE_GONE);
    assert!(is_proc_state_background(PROCESS_STATE_SERVICE) && !is_proc_state_background(PROCESS_STATE_IMPORTANT_BACKGROUND));
    assert_eq!(proc_state_name(PROCESS_STATE_CACHED_EMPTY), "CEM");
}
