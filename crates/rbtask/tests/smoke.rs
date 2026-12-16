mod common;
use common::*;
use rbtask::*;

#[test]
fn launch_new_task_starts_process_then_launches_and_resumes() {
    let mut h = H::new().manual();
    let a = info("com.a", "A");
    assert_eq!(h.shell_launch(&a), start::START_SUCCESS);
    assert_eq!(h.take(), vec!["task+1", "proc:com.a"]);
    let pid = h.attach("com.a", a.uid);
    h.pump();
    let t = h.newest();
    assert_eq!(h.take(), vec![n("launch", t).replace("launch#", "launch#") + "(resume)", n("top", t) + "+"]);
    assert_eq!(h.st(t), ActivityState::Resumed);
    assert_eq!(h.tm.top_resumed_activity(), Some(t));
    let _ = pid;
}

#[test]
fn start_b_pauses_a_then_launches_b_then_stops_a() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.b", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    h.take();
    assert_eq!(h.launch_from(ta, &b, 0), start::START_SUCCESS);
    let tb = h.newest();
    let seq = h.take();
    println!("{seq:?}");
    assert_eq!(
        seq,
        vec![
            n("top", ta) + "-",
            n("pause", ta),
            "proc:com.b".to_string(),
            format!("launch#{}(resume)", tb.0),
            n("top", tb) + "+",
            n("stop", ta),
        ]
    );
    assert_eq!(h.st(ta), ActivityState::Stopped);
    assert_eq!(h.st(tb), ActivityState::Resumed);
}

#[test]
fn back_finishes_top_and_resumes_below() {
    let mut h = H::new();
    let a = info("com.a", "A");
    let b = info("com.b", "B");
    h.shell_launch(&a);
    let ta = h.newest();
    h.launch_from(ta, &b, 0);
    let tb = h.newest();
    h.take();
    h.back(tb);
    let seq = h.take();
    println!("{seq:?}");
    assert!(!h.exists(tb));
    assert_eq!(h.st(ta), ActivityState::Resumed);
}
