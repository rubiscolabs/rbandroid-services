//! Client processes: attach, death, crash, start failure
//! (`WindowProcessController.handleAppDied`, `RootWindowContainer.attachApplication`,
//! `Task.finishTopCrashedActivityLocked`, `ActivityRecord.handleAppDied`).

use crate::manager::*;
use crate::model::*;
use crate::types::*;

impl TaskManager {
    /// The process `process_name`/`uid` is up with main thread `app` (`attachApplication`). Every
    /// visible activity of that process that was waiting for it gets launched.
    pub fn process_attached(&mut self, pid: Pid, process_name: &str, uid: Uid, app: AppThread) {
        let key = ProcKey { name: process_name.to_string(), uid };
        // A previous incarnation with another pid is dead.
        if let Some(old) = self.procs.get(&key).and_then(|p| p.pid) {
            if old != pid {
                self.handle_process_death(&key);
                self.pid_map.remove(&old);
            }
        }
        let now = self.now;
        let p = self.procs.entry(key.clone()).or_insert(Process {
            key: key.clone(),
            pid: None,
            app: None,
            requested_at: now,
            ever_launched: false,
        });
        p.pid = Some(pid);
        p.app = Some(app);
        self.pid_map.insert(pid, key);
        self.mutations += 1;
        self.settle();
    }

    /// The process with `pid` died without warning (low-memory kill, `kill -9`, binder death).
    pub fn process_died(&mut self, pid: Pid) {
        let Some(key) = self.pid_map.remove(&pid) else { return };
        self.procs.remove(&key);
        self.forward = false;
        self.handle_process_death(&key);
        self.settle();
    }

    /// The process crashed and the system finishes its top activities first
    /// (`finishTopCrashedActivities`), then it is gone.
    pub fn app_crashed(&mut self, pid: Pid) {
        let Some(key) = self.pid_map.get(&pid).cloned() else { return };
        self.forward = false;
        for tid in self.tasks_top_down() {
            if !self.tasks.contains_key(&tid) {
                continue;
            }
            let Some(top) = self.top_running(tid) else { continue };
            if self.rec(top).app.as_ref() != Some(&key) {
                continue;
            }
            self.finish_if_possible(top, RESULT_CANCELED, None, "crashed");
            if let Some(below) = self.activity_below(top) {
                if self.records.contains_key(&below)
                    && self.rec(below).app.as_ref() == Some(&key)
                    && matches!(
                        self.rec(below).state,
                        ActivityState::Started | ActivityState::Resumed | ActivityState::Pausing | ActivityState::Paused
                    )
                {
                    self.finish_if_possible(below, RESULT_CANCELED, None, "crashed");
                }
            }
        }
        self.pid_map.remove(&pid);
        self.procs.remove(&key);
        self.handle_process_death(&key);
        self.settle();
    }

    /// The process requested for `process_name`/`uid` could not be started.
    pub fn process_start_failed(&mut self, process_name: &str, uid: Uid) {
        let key = ProcKey { name: process_name.to_string(), uid };
        self.fail_process_start(&key);
        self.settle();
    }

    /// Launch timeout / start failure: the activities waiting for the process are finished with
    /// `RESULT_CANCELED` (deliberate: Android would keep waiting for the AMS verdict).
    pub(crate) fn fail_process_start(&mut self, key: &ProcKey) {
        if self.procs.get(key).map(|p| p.app.is_some()).unwrap_or(true) {
            return;
        }
        self.procs.remove(key);
        let waiting: Vec<ActivityToken> = self
            .records
            .values()
            .filter(|r| !r.finishing && r.app.is_none() && r.info.process_name == key.name && r.info.uid == key.uid)
            .map(|r| r.token)
            .collect();
        for a in waiting {
            if self.records.contains_key(&a) && !self.rec(a).finishing {
                self.finish_if_possible(a, RESULT_CANCELED, None, "process-start-failed");
            }
        }
    }

    /// `WindowProcessController.handleAppDied`: for each activity of the process decide between
    /// removal and keeping it (restartable from its saved state).
    pub(crate) fn handle_process_death(&mut self, key: &ProcKey) {
        let mut victims: Vec<ActivityToken> =
            self.records.values().filter(|r| r.app.as_ref() == Some(key)).map(|r| r.token).collect();
        victims.sort_by_key(|t| std::cmp::Reverse(self.rec(*t).seq));
        // removeHistoryRecords
        for v in &victims {
            self.stopping.retain(|x| x != v);
            self.finishing_list.retain(|x| x != v);
            self.no_history.retain(|x| x != v);
            self.rec_mut(*v).idle_deadline = None;
        }
        for v in victims {
            if !self.records.contains_key(&v) {
                continue;
            }
            let now = self.now;
            let (remove, was_waiting_top) = {
                let r = self.rec(v);
                let remove = (!r.have_state && !r.state_not_needed && r.state != ActivityState::RestartingProcess)
                    || r.finishing
                    || (!r.visible_requested
                        && r.launch_count > 2
                        && r.last_launch_time > now.saturating_sub(timeouts::RELAUNCH_LOOP_WINDOW));
                (remove, self.waiting_top_lost == Some(v))
            };
            if was_waiting_top {
                self.waiting_top_lost = None;
                self.top_lost_deadline = None;
            }
            // cleanUp(cleanServices, setState = true)
            self.remove_timeouts(v);
            self.set_state(v, ActivityState::Destroyed);
            self.rec_mut(v).app = None;
            self.rec_mut(v).app_stopped = false;
            if self.last_reported_top == Some(v) {
                self.last_reported_top = None;
            }
            if self.top_resumed == Some(v) {
                self.top_resumed = None;
            }
            if remove {
                self.remove_from_history(v);
            }
        }
        self.mutations += 1;
    }
}
