//! Task affinity / reset, move to front/back, back handling, recents, removal.
mod common;
use common::*;
use rbtask::flags::*;
use rbtask::*;

#[test]
fn allow_task_reparenting_moves_the_activity_to_the_task_of_its_affinity() {
    let mut h = H::new();
    let mail = info("com.mail", "Main");
    let mut compose = info("com.mail", "Compose");
    compose.flags |= info_flags::ALLOW_TASK_REPARENTING;
    let browser = info("com.browser", "Main");
    // Mail runs in its own task, Browser in another; Browser starts Compose (same task).
    h.shell_launch(&mail);
    let tmail = h.newest();
    let t_mail = h.task_of(tmail);
    h.shell_launch(&browser);
    let tbr = h.newest();
    let t_br = h.task_of(tbr);
    h.launch_from(tbr, &compose, 0);
    let tcomp = h.newest();
    assert_eq!(h.task_of(tcomp), t_br);
    // Mail was minimised; the launcher shows it again (MAIN/LAUNCHER + RESET_TASK_IF_NEEDED, what
    // real launchers send).
    h.visible(t_mail, false);
    h.clear();
    let intent = Intent::main_launcher(mail.component.clone()).with_flags(NEW_TASK | RESET_TASK_IF_NEEDED);
    let code = h.start(StartRequest::new(Caller::system(), intent, mail.clone()));
    assert_eq!(code, start::START_TASK_TO_FRONT);
    assert_eq!(h.task_of(tcomp), t_mail, "Compose moved into the Mail task");
    assert_eq!(h.stack(t_mail), vec![tmail, tcomp]);
    assert_eq!(h.stack(t_br), vec![tbr]);
    assert_eq!(h.st(tcomp), ActivityState::Resumed);
    assert_eq!(h.tm.focused_task(), Some(t_mail));
}

#[test]
fn without_allow_task_reparenting_nothing_moves() {
    let mut h = H::new();
    let mail = info("com.mail", "Main");
    let compose = info("com.mail", "Compose");
    let browser = info("com.browser", "Main");
    h.shell_launch(&mail);
    let t_mail = h.task_of(h.newest());
    h.shell_launch(&browser);
    let tbr = h.newest();
    h.launch_from(tbr, &compose, 0);
    let tcomp = h.newest();
    let t_br = h.task_of(tbr);
    let intent = Intent::main_launcher(mail.component.clone()).with_flags(NEW_TASK | RESET_TASK_IF_NEEDED);
    h.start(StartRequest::new(Caller::system(), intent, mail.clone()));
    assert_eq!(h.task_of(tcomp), t_br);
    assert_eq!(h.stack(t_mail).len(), 1);
}

#[test]
fn finish_on_task_launch_activities_are_finished_when_the_task_is_reset() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = with_flags(info("com.a", "B"), info_flags::FINISH_ON_TASK_LAUNCH);
    let c = info("com.a", "C");
    h.shell_launch(&a);
    let ta = h.newest();
    let t = h.task_of(ta);
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    h.launch_from(tb, &c, 0);
    let tc = h.newest();
    h.visible(t, false);
    let intent = Intent::main_launcher(a.component.clone()).with_flags(NEW_TASK | RESET_TASK_IF_NEEDED);
    h.start(StartRequest::new(Caller::system(), intent, a.clone()));
    assert!(!h.exists(tb), "finishOnTaskLaunch activity is gone");
    assert!(h.exists(ta));
    // C sat above B and has no result chain: it is kept.
    assert!(h.exists(tc));
}

#[test]
fn clear_task_on_launch_resets_the_task_to_its_root() {
    let mut h = H::new();
    let a = with_flags(info("com.a", "A"), info_flags::CLEAR_TASK_ON_LAUNCH);
    let b = info("com.a", "B");
    let c = info("com.a", "C");
    h.shell_launch(&a);
    let ta = h.newest();
    let t = h.task_of(ta);
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    h.launch_from(tb, &c, 0);
    h.visible(t, false);
    let intent = Intent::main_launcher(a.component.clone()).with_flags(NEW_TASK | RESET_TASK_IF_NEEDED);
    h.start(StartRequest::new(Caller::system(), intent, a.clone()));
    assert_eq!(h.stack(t), vec![ta]);
    assert_eq!(h.st(ta), ActivityState::Resumed);
}

#[test]
fn reparenting_to_a_missing_affinity_creates_a_background_task() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let mut x = info("com.a", "X");
    x.task_affinity = "com.other".into();
    x.flags |= info_flags::ALLOW_TASK_REPARENTING;
    h.shell_launch(&a);
    let ta = h.newest();
    let t = h.task_of(ta);
    h.launch_from(ta, &x, 0);
    let tx = h.newest();
    h.visible(t, false);
    h.clear();
    let intent = Intent::main_launcher(a.component.clone()).with_flags(NEW_TASK | RESET_TASK_IF_NEEDED);
    h.start(StartRequest::new(Caller::system(), intent, a.clone()));
    let t2 = h.task_of(tx);
    assert_ne!(t2, t);
    assert_eq!(h.stack(t2), vec![tx]);
    assert!(!h.tm.task_is_visible(t2));
    assert!(h.tm.task_in_recents(t2));
    assert!(h.seq().iter().any(|s| s.starts_with("task+")));
}

#[test]
fn move_task_to_front_raises_focuses_and_resumes() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.b", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    let t1 = h.task_of(ta);
    h.shell_launch(&b);
    let tb = h.newest();
    h.visible(t1, false);
    assert_eq!(h.st(ta), ActivityState::Stopped);
    h.clear();
    assert!(h.tm.move_task_to_front(t1, 0));
    h.pump();
    assert_eq!(h.tm.task_z_order().last(), Some(&t1));
    assert_eq!(h.tm.focused_task(), Some(t1));
    assert_eq!(h.st(ta), ActivityState::Resumed);
    assert!(h.has(&format!("front:{t1}")));
    assert_eq!(h.tm.recents_order()[0], t1);
    assert_eq!(h.tm.top_resumed_activity(), Some(ta));
    assert!(!h.tm.move_task_to_front(999, 0));
    let _ = tb;
}

#[test]
fn moving_the_front_task_to_the_front_again_changes_nothing() {
    // a desktop window raises its task on every pointer press: the second raise of the same task is not a focus change
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.b", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    let t1 = h.task_of(ta);
    h.shell_launch(&b);
    let tb = h.newest();
    let t2 = h.task_of(tb);
    h.clear();
    assert!(h.tm.move_task_to_front(t2, 0));
    h.pump();
    assert!(h.seq().is_empty(), "already in front and focused: no effect at all, got {:?}", h.seq());
    assert_eq!(h.tm.focused_task(), Some(t2));
    assert_eq!(h.tm.top_resumed_activity(), Some(tb));
    assert_eq!(h.st(tb), ActivityState::Resumed);
    // a real change still happens, and the same call twice after it is again nothing
    assert!(h.tm.move_task_to_front(t1, 0));
    h.pump();
    assert_eq!(h.tm.focused_task(), Some(t1));
    h.clear();
    assert!(h.tm.move_task_to_front(t1, 0));
    h.pump();
    assert!(h.seq().is_empty(), "{:?}", h.seq());
}

#[test]
fn move_task_to_back_hides_the_task_and_focus_moves_on() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.b", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    let t1 = h.task_of(ta);
    h.shell_launch(&b);
    let tb = h.newest();
    let t2 = h.task_of(tb);
    h.clear();
    assert!(h.tm.move_task_to_back(t2));
    h.pump();
    assert_eq!(h.tm.task_z_order().first(), Some(&t2));
    assert_eq!(h.tm.focused_task(), Some(t1));
    assert_eq!(h.st(tb), ActivityState::Stopped);
    assert_eq!(h.tm.top_resumed_activity(), Some(ta));
    assert!(h.has(&format!("back:{t2}")));
    // moveActivityTaskToBack(nonRoot=false) only works for the root.
    let c = info("com.a", "C");
    h.launch_from(ta, &c, 0);
    let tc = h.newest();
    assert!(!h.tm.move_activity_task_to_back(tc, false));
    assert!(h.tm.move_activity_task_to_back(tc, true));
}

#[test]
fn back_on_the_root_launched_from_the_shell_moves_the_task_to_the_back_instead_of_finishing() {
    let mut h = H::new();
    let a = info("com.a", "A");
    h.shell_launch(&a);
    let ta = h.newest();
    let t = h.task_of(ta);
    h.clear();
    h.back(ta);
    assert!(h.exists(ta) && !h.tm.activity_finishing(ta));
    assert!(!h.tm.task_is_visible(t));
    assert!(h.has(&format!("back:{t}")));
    assert!(!h.has(&n("reqfinish", ta)));
    assert_eq!(h.st(ta), ActivityState::Stopped);
}

#[test]
fn back_on_a_root_launched_by_another_app_finishes_it() {
    let mut h = H::new();
    let a = info("com.a", "A");
    h.launch_ctx(10_999, "com.svc", &a, 0);
    let ta = h.newest();
    h.clear();
    h.back(ta);
    assert!(h.has(&n("reqfinish", ta)));
    assert!(!h.exists(ta));
}

#[test]
fn back_on_a_root_with_a_non_main_intent_finishes_it() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let intent = Intent::for_component(a.component.clone()).with_action("android.intent.action.VIEW");
    h.start(StartRequest::new(Caller::system(), intent, a.clone()));
    let ta = h.newest();
    h.back(ta);
    assert!(!h.exists(ta));
}

#[test]
fn back_on_the_root_with_activities_above_finishes_the_top_only() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.a", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    h.back(tb);
    assert!(!h.exists(tb));
    assert_eq!(h.st(ta), ActivityState::Resumed);
    // Now A is alone and back moves the task to the back.
    h.back(ta);
    assert!(h.exists(ta));
    assert!(!h.tm.task_is_visible(h.task_of(ta)));
}

#[test]
fn recents_are_ordered_most_recently_used_first() {
    let mut h = H::new();
    let mut tasks = vec![];
    for i in 0..4 {
        h.shell_launch(&info(&format!("com.app{i}"), "Main"));
        tasks.push(h.task_of(h.newest()));
    }
    assert_eq!(h.tm.recents_order(), vec![tasks[3], tasks[2], tasks[1], tasks[0]]);
    h.tm.move_task_to_front(tasks[1], 0);
    h.pump();
    assert_eq!(h.tm.recents_order(), vec![tasks[1], tasks[3], tasks[2], tasks[0]]);
    let infos = h.tm.get_recent_tasks(10, 0);
    assert_eq!(infos.iter().map(|i| i.task_id).collect::<Vec<_>>(), h.tm.recents_order());
    assert_eq!(h.tm.get_recent_tasks(2, 0).len(), 2);
    assert!(infos[0].running);
    assert_eq!(infos[0].base_activity, Some(comp("com.app1", "Main")));
}

#[test]
fn recents_are_trimmed_to_the_maximum_and_the_trimmed_task_is_removed() {
    let mut cfg = TaskManagerConfig::default();
    cfg.max_recent_tasks = 3;
    let mut h = H::with_config(cfg);
    let mut acts = vec![];
    let mut tasks = vec![];
    for i in 0..4 {
        h.shell_launch(&info(&format!("com.app{i}"), "Main"));
        acts.push(h.newest());
        tasks.push(h.task_of(h.newest()));
    }
    assert_eq!(h.tm.recents_order().len(), 3);
    assert!(!h.tm.task_in_recents(tasks[0]));
    assert!(!h.exists(acts[0]), "trimmed task's activities were finished");
    assert!(!h.tm.task_exists(tasks[0]));
}

#[test]
fn a_new_task_with_the_same_affinity_replaces_the_older_one_in_recents() {
    let mut h = H::new();
    let a = info("com.a", "A");
    h.shell_launch(&a);
    let ta = h.newest();
    let t1 = h.task_of(ta);
    // A singleInstance activity of the same app gets a task of its own with the same affinity:
    // RecentTasks.add trims the older task from the list (it stays alive, just not listed).
    let si = with_mode(info("com.a", "SI"), LaunchMode::SingleInstance);
    h.launch_from(ta, &si, 0);
    let t2 = h.task_of(h.newest());
    assert_ne!(t1, t2);
    assert_eq!(h.tm.recents_order(), vec![t2]);
    assert!(!h.tm.task_in_recents(t1));
    assert!(h.tm.task_attached(t1), "still a running task");
    assert!(h.exists(ta));
    // MULTIPLE_TASK keeps both listed.
    let p = with_mode(info("com.a", "P"), LaunchMode::SingleInstancePerTask);
    h.launch_from(ta, &p, MULTIPLE_TASK);
    let t3 = h.task_of(h.newest());
    h.launch_from(ta, &p, MULTIPLE_TASK);
    let t4 = h.task_of(h.newest());
    assert_ne!(t3, t4);
    assert!(h.tm.recents_order().contains(&t3) && h.tm.recents_order().contains(&t4));
}

#[test]
fn remove_task_finishes_its_activities_and_drops_it_from_recents() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.a", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    let t = h.task_of(ta);
    h.clear();
    assert!(h.tm.remove_task(t));
    h.pump();
    assert!(!h.exists(ta) && !h.exists(tb));
    assert!(!h.tm.task_exists(t));
    assert!(h.tm.recents_order().is_empty());
    assert!(h.has(&format!("task-{t}")));
    assert!(!h.tm.remove_task(t), "already gone");
}

#[test]
fn removing_a_visible_task_pauses_its_top_first() {
    let mut h = H::new().manual();
    h.auto_process = true;
    let a = info("com.a", "A");
    h.shell_launch(&a);
    let ta = h.newest();
    h.resumed(ta);
    let t = h.task_of(ta);
    h.clear();
    h.tm.remove_task(t);
    h.pump();
    assert_eq!(h.take(), vec![n("top", ta) + "-", n("pause", ta) + "(fin)"]);
    h.top_lost(ta);
    h.paused(ta);
    assert_eq!(h.take(), vec![n("destroy", ta) + "(fin)"]);
    h.destroyed(ta);
    assert!(!h.tm.task_exists(t));
}

#[test]
fn excluded_from_recents_tasks_are_listed_only_on_request_or_when_on_screen() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let x = info("com.x", "X");
    let intent = Intent::main_launcher(x.component.clone()).with_flags(EXCLUDE_FROM_RECENTS);
    h.shell_launch(&a);
    let t1 = h.task_of(h.newest());
    h.start(StartRequest::new(Caller::system(), intent, x.clone()));
    let tx = h.task_of(h.newest());
    // On screen: listed.
    assert!(h.tm.get_recent_tasks(10, 0).iter().any(|i| i.task_id == tx));
    // In the background: only with WITH_EXCLUDED.
    h.tm.move_task_to_back(tx);
    h.pump();
    assert!(!h.tm.get_recent_tasks(10, 0).iter().any(|i| i.task_id == tx));
    assert!(h.tm.get_recent_tasks(10, recent::WITH_EXCLUDED).iter().any(|i| i.task_id == tx));
    assert!(h.tm.get_recent_tasks(10, 0).iter().any(|i| i.task_id == t1));
}

#[test]
fn set_exclude_from_recents_flips_the_flag_of_the_base_intent_like_app_task_impl() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.b", "B");
    h.shell_launch(&a);
    let ta = h.task_of(h.newest());
    h.shell_launch(&b);
    // `AppTaskImpl.setExcludeFromRecents(true)` on the background task: gone from the default list, still there WITH_EXCLUDED
    assert!(h.tm.get_recent_tasks(10, 0).iter().any(|i| i.task_id == ta));
    assert!(h.tm.set_task_exclude_from_recents(ta, true));
    h.tm.move_task_to_back(ta);
    h.pump();
    assert!(h.tm.task_base_intent(ta).unwrap().flags & EXCLUDE_FROM_RECENTS != 0);
    assert!(!h.tm.get_recent_tasks(10, 0).iter().any(|i| i.task_id == ta));
    assert!(h.tm.get_recent_tasks(10, recent::WITH_EXCLUDED).iter().any(|i| i.task_id == ta));
    // `false` clears exactly that bit
    assert!(h.tm.set_task_exclude_from_recents(ta, false));
    assert_eq!(h.tm.task_base_intent(ta).unwrap().flags & EXCLUDE_FROM_RECENTS, 0);
    assert!(h.tm.get_recent_tasks(10, 0).iter().any(|i| i.task_id == ta));
    // an unknown task id is the caller's IllegalArgumentException
    assert!(!h.tm.set_task_exclude_from_recents(9999, true));
}

#[test]
fn manifest_exclude_from_recents_flag_is_copied_to_the_intent() {
    let mut h = H::new();
    let x = with_flags(info("com.x", "X"), info_flags::EXCLUDE_FROM_RECENTS);
    h.shell_launch(&x);
    let tx = h.newest();
    assert!(h.tm.activity_intent(tx).unwrap().flags & EXCLUDE_FROM_RECENTS != 0);
    let t = h.task_of(tx);
    h.tm.move_task_to_back(t);
    h.pump();
    assert!(h.tm.get_recent_tasks(10, 0).is_empty());
}

#[test]
fn auto_remove_from_recents_activity_leaves_no_trace() {
    let mut h = H::new();
    let x = with_flags(info("com.x", "X"), info_flags::AUTO_REMOVE_FROM_RECENTS);
    h.shell_launch(&x);
    let tx = h.newest();
    let t = h.task_of(tx);
    h.finish(tx);
    assert!(!h.tm.task_exists(t));
    assert!(h.tm.recents_order().is_empty());
}

#[test]
fn an_empty_task_in_recents_can_be_started_again_from_recents() {
    let mut h = H::new();
    let a = info("com.a", "A");
    h.shell_launch(&a);
    let ta = h.newest();
    let t = h.task_of(ta);
    h.finish(ta);
    assert!(h.tm.task_in_recents(t) && !h.tm.task_attached(t));
    let infos = h.tm.get_recent_tasks(10, 0);
    assert_eq!(infos.len(), 1);
    assert!(!infos[0].running);
    h.clear();
    assert_eq!(h.tm.start_activity_from_recents(t), Ok(start::START_SUCCESS));
    h.pump();
    let na = h.newest();
    assert_ne!(na, ta);
    assert_eq!(h.task_of(na), t, "same task id");
    assert!(h.tm.task_attached(t));
    assert_eq!(h.st(na), ActivityState::Resumed);
    assert!(h.has(&format!("task+{t}")));
    // A running task is just brought to front.
    assert_eq!(h.tm.start_activity_from_recents(t), Ok(start::START_TASK_TO_FRONT));
    assert!(h.tm.start_activity_from_recents(777).is_err());
}

#[test]
fn get_tasks_lists_running_tasks_top_first() {
    let mut h = H::new();
    for i in 0..3 {
        h.shell_launch(&info(&format!("com.app{i}"), "Main"));
    }
    let tasks = h.tm.get_tasks(10);
    assert_eq!(tasks.len(), 3);
    assert!(tasks[0].focused && tasks[0].visible);
    assert_eq!(tasks[0].base_activity, Some(comp("com.app2", "Main")));
    assert_eq!(h.tm.get_tasks(1).len(), 1);
}

#[test]
fn removing_all_visible_recent_tasks() {
    let mut h = H::new();
    for i in 0..3 {
        h.shell_launch(&info(&format!("com.app{i}"), "Main"));
    }
    h.tm.remove_all_visible_recent_tasks();
    h.pump();
    assert!(h.tm.recents_order().is_empty());
    assert!(h.tm.task_z_order().is_empty());
}

#[test]
fn set_task_order_reorders_focus() {
    let mut h = H::new();
    let mut tasks = vec![];
    for i in 0..3 {
        h.shell_launch(&info(&format!("com.app{i}"), "Main"));
        tasks.push(h.task_of(h.newest()));
    }
    h.tm.set_task_order(&[tasks[2], tasks[1], tasks[0]]);
    h.pump();
    assert_eq!(h.tm.task_z_order(), vec![tasks[2], tasks[1], tasks[0]]);
    assert_eq!(h.tm.focused_task(), Some(tasks[0]));
}

#[test]
fn launching_from_a_background_task_does_not_steal_focus_when_started_in_background() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.b", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    h.shell_launch(&b);
    let tb = h.newest();
    let focus_before = h.tm.focused_task();
    let mut c = info("com.a", "C");
    c.task_affinity = "bg".into();
    let mut req = StartRequest::new(h.caller_of(ta), Intent::for_component(c.component.clone()).with_flags(NEW_TASK), c.clone()).from_activity(ta);
    req.options.avoid_move_to_front = true;
    h.start(req);
    assert_eq!(h.tm.focused_task(), focus_before);
    let _ = tb;
}

#[test]
fn bulky_task_is_aborted() {
    let mut h = H::new();
    let a = info("com.a", "A");
    h.shell_launch(&a);
    let ta = h.newest();
    let t = h.task_of(ta);
    let mut last = ta;
    for _ in 0..timeouts::MAX_TASK_WEIGHT {
        h.launch_from(last, &a, 0);
        last = h.newest();
    }
    assert!(h.stack(t).len() > timeouts::MAX_TASK_WEIGHT);
    let code = h.launch_from(last, &a, 0);
    assert_eq!(code, start::START_ABORTED);
    assert!(!h.tm.task_exists(t) || !h.tm.task_attached(t));
}
