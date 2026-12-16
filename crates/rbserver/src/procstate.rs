//! rbtask -> rbproc: the activity state of every process and the top app.
//!
//! In AOSP `WindowProcessController` tells `OomAdjuster` (through `ActivityTaskManagerInternal`) whether a process has activities,
//! whether they are visible/paused/stopping and which process hosts the top resumed activity; that is what makes a uid
//! `PROCESS_STATE_TOP` and therefore lets its app call `startForegroundService()` / start activities from its service. `rbtask` keeps
//! the records but nothing forwarded them (`ProcessManager::set_activity_state` / `set_top_app` had no caller), so every app was
//! "in the background": `ForegroundServiceStartNotAllowedException` for an app with a resumed activity (stage 8, `suite` app).
//! A 100 ms poll of the task core is enough (the OomAdjuster itself runs on a timer); only changes are pushed.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use rbproc::ActivityState as ProcActivity;
use rbsvc_am::{Core, ProcessDirectory};
use rbsvc_task::TaskService;
use rbtask::ActivityState as A;

pub fn spawn(task: TaskService, am: Arc<Core>) {
    std::thread::Builder::new()
        .name("rbtask-procstate".into())
        .spawn(move || {
            let mut last: HashMap<(String, i32), ProcActivity> = HashMap::new();
            let mut last_top: Option<(String, i32)> = None;
            loop {
                std::thread::sleep(Duration::from_millis(100));
                let (now, top) = task.with_core(|c| {
                    let mut m: HashMap<(String, i32), ProcActivity> = HashMap::new();
                    let top = c.top_resumed_activity().and_then(|a| c.activity_process(a));
                    for a in c.all_activities() {
                        let Some(key) = c.activity_process(a) else { continue };
                        let Some(st) = c.activity_state(a) else { continue };
                        let e = m.entry(key.clone()).or_insert_with(|| ProcActivity { has_activities: true, has_shown_ui: true, ..Default::default() });
                        match st {
                            A::Resumed | A::Started => e.visible = true,
                            A::Pausing | A::Paused => {
                                e.paused = true;
                                e.visible |= c.activity_visible_requested(a);
                            }
                            A::Stopping => e.stopping = true,
                            _ => {}
                        }
                        if c.activity_finishing(a) && matches!(st, A::Stopping) {
                            e.stopping_finishing = true;
                        }
                    }
                    for (k, e) in m.iter_mut() {
                        e.min_task_layer = if Some(k) == top.as_ref() { 0 } else { 1 };
                        // a resumed activity is not "paused"
                        if e.visible && Some(k) == top.as_ref() {
                            e.paused = false;
                        }
                    }
                    (m, top)
                });
                if now == last && top == last_top {
                    continue;
                }
                am.with_process_manager(&mut |pm, t| {
                    // processes that lost their last activity
                    for k in last.keys() {
                        if !now.contains_key(k) {
                            if let Some(id) = pm.find_process(&k.0, k.1) {
                                pm.set_activity_state(t, id, ProcActivity::default());
                            }
                        }
                    }
                    for (k, st) in &now {
                        if last.get(k) != Some(st) {
                            if let Some(id) = pm.find_process(&k.0, k.1) {
                                pm.set_activity_state(t, id, st.clone());
                            }
                        }
                    }
                    if top != last_top {
                        let id = top.as_ref().and_then(|k| pm.find_process(&k.0, k.1));
                        pm.set_top_app(t, id);
                    }
                });
                last = now;
                last_top = top;
            }
        })
        .expect("procstate thread");
}
