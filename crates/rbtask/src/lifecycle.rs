//! The activity lifecycle state machine and the `IActivityClientController` methods.
//!
//! Android references (all under services/core/java/com/android/server/wm):
//! `TaskFragment.resumeTopActivity/startPausing/completePause`, `ActivityRecord.finishIfPossible/
//! completeFinishing/destroyIfPossible/destroyImmediately/removeFromHistory/stopIfPossible/
//! activityStopped/activityPaused/handleAppDied`, `ActivityTaskSupervisor.realStartActivityLocked/
//! activityIdleInternal/processStoppingAndFinishingActivities`.
//!
//! Structure: every public input mutates state, then calls [`TaskManager::settle`], which runs the
//! "resume focused tasks top activities / ensure activities visible" pass until nothing changes.

use crate::effects::*;
use crate::manager::*;
use crate::model::*;
use crate::tasks::ConfigAction;
use crate::types::*;

/// Result of `ActivityRecord.finishIfPossible` (`FINISH_RESULT_*`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FinishResult {
    /// Already finishing or not in a task: nothing done.
    Cancelled,
    /// Finish started; the record will be removed later.
    Requested,
    /// The record has been removed from history already.
    Removed,
}

fn on_screen(s: ActivityState) -> bool {
    matches!(
        s,
        ActivityState::Resumed | ActivityState::Pausing | ActivityState::Paused | ActivityState::Started
    )
}

impl TaskManager {
    // =====================================================================================
    // settle: the resume/visibility loop
    // =====================================================================================

    /// Run the pass until it reaches a fixed point, run zero-delay posted work, then report the
    /// top resumed activity. Called at the end of every public input.
    pub(crate) fn settle(&mut self) {
        for _ in 0..10_000 {
            let before = self.mutations;
            self.flush_posted();
            self.pass();
            self.update_top_resumed();
            if self.idle_now {
                self.idle_now = false;
                self.activity_idle_internal(None, false, true);
            }
            if self.mutations == before && self.posted.is_empty() && !self.idle_now {
                break;
            }
        }
        self.update_top_resumed();
        self.user_leaving = false;
        self.forward = true;
    }

    fn flush_posted(&mut self) {
        while !self.posted.is_empty() {
            let p = self.posted.remove(0);
            match p {
                Posted::Result { target, from, info } => self.deliver_result(target, from, info),
            }
        }
    }

    /// One pass over all attached tasks, top to bottom.
    pub(crate) fn pass(&mut self) {
        for tid in self.tasks_top_down() {
            if self.tasks.get(&tid).map(|t| t.attached) != Some(true) {
                continue;
            }
            self.update_task(tid);
        }
    }

    /// The set of activities of `tid` that should be visible, top to bottom
    /// (`TaskFragment.getVisibility`/`ActivityRecord.shouldBeVisible`, simplified): the top
    /// running activity and, while it is translucent, the ones below. While an opaque top is still
    /// launching, the on-screen activity right below stays visible (it hides only once the new one
    /// is resumed, as Android keeps it until the transition ends).
    pub(crate) fn visible_set(&self, tid: TaskId) -> Vec<ActivityToken> {
        let t = self.task(tid);
        if !t.visible {
            return vec![];
        }
        let mut it = t.activities.iter().rev().copied().filter(|a| !self.rec(*a).finishing);
        let Some(top) = it.next() else { return vec![] };
        let mut set = vec![top];
        let tr = self.rec(top);
        enum Mode {
            Chain,
            Bridge,
            Done,
        }
        let mut mode = if tr.info.translucent {
            Mode::Chain
        } else if !on_screen(tr.state) {
            Mode::Bridge
        } else {
            Mode::Done
        };
        for b in it {
            match mode {
                Mode::Done => break,
                Mode::Chain => {
                    set.push(b);
                    if !self.rec(b).info.translucent {
                        mode = Mode::Done;
                    }
                }
                Mode::Bridge => {
                    if on_screen(self.rec(b).state) {
                        set.push(b);
                        mode = if self.rec(b).info.translucent { Mode::Chain } else { Mode::Done };
                    } else {
                        mode = Mode::Done;
                    }
                }
            }
        }
        set
    }

    fn update_task(&mut self, tid: TaskId) {
        let top = self.top_running(tid);
        let vis = self.visible_set(tid);
        // `ActivityRecord.isFocusable`: the activities of the pinned task cannot take focus (`WindowConfiguration.canReceiveKeys`),
        // so they stay visible but PAUSED (`shouldPauseActivity`) unless the manifest says `alwaysFocusable`.
        let pinned = self.task(tid).pip.is_some();
        let acts: Vec<ActivityToken> = self
            .task(tid)
            .activities
            .iter()
            .rev()
            .copied()
            .filter(|a| !self.rec(*a).finishing)
            .collect();
        // A finishing activity that is still resumed (its pause was deferred behind another pause
        // of the task) is paused now (`resumeTopActivity` -> `startPausing(mResumedActivity)`).
        let finishing_resumed: Vec<ActivityToken> = self
            .task(tid)
            .activities
            .iter()
            .rev()
            .copied()
            .filter(|a| self.rec(*a).finishing && self.rec(*a).state == ActivityState::Resumed)
            .collect();
        for a in finishing_resumed {
            let pausing_in_task = self.task(tid).activities.iter().any(|x| self.rec(*x).state == ActivityState::Pausing);
            if !pausing_in_task && self.records.contains_key(&a) {
                self.start_pausing(a, top, false);
            }
        }
        // Pass 1 + 2: pause what must pause, hide what must be hidden.
        for &a in &acts {
            if !self.records.contains_key(&a) {
                continue;
            }
            let in_vis = vis.contains(&a);
            let st = self.rec(a).state;
            if !in_vis {
                if self.rec(a).visible_requested {
                    self.set_visibility(a, false);
                }
                match st {
                    ActivityState::Resumed => {
                        let ul = self.user_leaving;
                        self.start_pausing(a, None, ul);
                    }
                    ActivityState::Paused | ActivityState::Started => {
                        self.add_to_stopping(a, true, false);
                    }
                    _ => {}
                }
            } else if Some(a) != top && st == ActivityState::Resumed {
                let ul = self.user_leaving;
                self.start_pausing(a, top, ul);
            } else if pinned && st == ActivityState::Resumed && !self.rec(a).info.has_flag(info_flags::ALWAYS_FOCUSABLE) {
                // entered picture-in-picture: no longer resumed, never stopped
                self.start_pausing(a, None, false);
            }
        }
        // Pass 3: bring up what must be visible.
        for &a in &vis {
            if !self.records.contains_key(&a) || self.rec(a).finishing {
                continue;
            }
            if !self.rec(a).visible_requested {
                self.set_visibility(a, true);
            }
            if Some(a) == top && !(pinned && !self.rec(a).info.has_flag(info_flags::ALWAYS_FOCUSABLE)) {
                self.try_resume(a);
            } else {
                self.ensure_active(a);
            }
        }
    }

    /// `ActivityRecord.setVisibility` (visibility requested for the app's windows).
    pub(crate) fn set_visibility(&mut self, a: ActivityToken, v: bool) {
        let r = self.rec_mut(a);
        if r.visible_requested == v {
            return;
        }
        r.visible_requested = v;
        let task = r.task;
        self.push(Effect::WindowVisibility { token: a, visible: v });
        if v {
            if let Some(t) = task {
                self.task_mut(t).has_been_visible = true;
            }
        }
    }

    /// A visible activity below the top (under a translucent top): make sure it is at least
    /// started (`ActivityRecord.makeActiveIfNeeded`).
    fn ensure_active(&mut self, a: ActivityToken) {
        match self.rec(a).state {
            ActivityState::Stopped => {
                if let Some(app) = self.app_of(a) {
                    self.stopping.retain(|x| *x != a);
                    match self.config_action(a) {
                        ConfigAction::Relaunch(config) => {
                            let (pr, pi) = {
                                let r = self.rec(a);
                                (r.results.iter().map(|p| p.info.clone()).collect(), r.new_intents.clone())
                            };
                            self.push(Effect::Relaunch {
                                app,
                                token: a,
                                config,
                                pending_results: pr,
                                pending_new_intents: pi,
                                then: FinalState::Pause,
                            });
                            let r = self.rec_mut(a);
                            r.results.clear();
                            r.new_intents.clear();
                            self.set_state(a, ActivityState::Paused);
                            self.rec_mut(a).app_stopped = false;
                            return;
                        }
                        ConfigAction::Change(config) => {
                            self.push(Effect::Start { app, token: a });
                            self.push(Effect::ConfigChange { app, token: a, config });
                        }
                        ConfigAction::None => self.push(Effect::Start { app, token: a }),
                    }
                    self.rec_mut(a).app_stopped = false;
                    self.set_state(a, ActivityState::Started);
                }
            }
            ActivityState::Initializing | ActivityState::Destroyed => {
                if !self.any_pausing() {
                    self.start_specific_activity(a, false);
                }
            }
            _ => {}
        }
    }

    /// Whether any activity is waiting for its pause to complete
    /// (`!RootWindowContainer.allPausedActivitiesComplete`).
    pub(crate) fn any_pausing(&self) -> bool {
        self.records.values().any(|r| r.state == ActivityState::Pausing)
    }

    // =====================================================================================
    // resume
    // =====================================================================================

    /// `TaskFragment.resumeTopActivity` for the top running activity `a` of a visible task.
    fn try_resume(&mut self, a: ActivityToken) {
        let st = self.rec(a).state;
        if st == ActivityState::Resumed || st == ActivityState::Pausing {
            return;
        }
        if self.any_pausing() {
            // Wait for the pause; start the process meanwhile ("startProcessAsync").
            if !self.attached(a) {
                let key = self.proc_key(a);
                self.request_process(a, key, true);
            }
            return;
        }
        if self.attached(a) {
            self.resume_running(a);
        } else {
            self.start_specific_activity(a, true);
        }
    }

    pub(crate) fn proc_key(&self, a: ActivityToken) -> ProcKey {
        let i = &self.rec(a).info;
        ProcKey { name: i.process_name.clone(), uid: i.uid }
    }

    /// "Resume running" path of `resumeTopActivity`: deliver results, new intents, resume.
    fn resume_running(&mut self, a: ActivityToken) {
        let app = self.app_of(a).expect("attached");
        self.resume_ops += 1;
        self.stopping.retain(|x| *x != a);
        let is_forward = self.forward || self.rec(a).is_forward;
        if self.rec(a).last_reported_config.is_none() {
            let cfg = self.task_config_for(a);
            self.rec_mut(a).last_reported_config = Some(cfg);
        }
        match self.config_action(a) {
            ConfigAction::Relaunch(config) => {
                // The relaunch item carries the pending results/intents and ends resumed.
                let (pr, pi) = {
                    let r = self.rec(a);
                    (r.results.iter().map(|p| p.info.clone()).collect(), r.new_intents.clone())
                };
                self.push(Effect::Relaunch {
                    app,
                    token: a,
                    config,
                    pending_results: pr,
                    pending_new_intents: pi,
                    then: FinalState::Resume { is_forward, send_compat_fake_focus: false },
                });
                self.set_state(a, ActivityState::Resumed);
                self.complete_resume(a);
                return;
            }
            ConfigAction::Change(config) => self.push(Effect::ConfigChange { app, token: a, config }),
            ConfigAction::None => {}
        }
        if !self.rec(a).finishing && !self.rec(a).results.is_empty() {
            let results: Vec<ResultInfo> = self.rec(a).results.iter().map(|p| p.info.clone()).collect();
            self.push(Effect::ActivityResult { app, token: a, results });
        }
        if !self.rec(a).new_intents.is_empty() {
            let intents = self.rec(a).new_intents.clone();
            self.push(Effect::NewIntent { app, token: a, intents, resume: true });
        }
        self.push(Effect::Resume { app, token: a, is_forward, send_compat_fake_focus: false });
        self.set_state(a, ActivityState::Resumed);
        self.complete_resume(a);
    }

    /// `ActivityRecord.completeResumeLocked`.
    fn complete_resume(&mut self, a: ActivityToken) {
        let now = self.now;
        let r = self.rec_mut(a);
        r.idle = false;
        r.results.clear();
        r.new_intents.clear();
        r.app_stopped = false;
        r.is_forward = false;
        r.idle_deadline = Some(now + timeouts::IDLE_TIMEOUT);
        let task = r.task;
        self.stopping.retain(|x| *x != a);
        if let Some(t) = task {
            self.task_mut(t).has_been_visible = true;
        }
    }

    /// `ActivityTaskSupervisor.startSpecificActivity`.
    pub(crate) fn start_specific_activity(&mut self, a: ActivityToken, and_resume: bool) {
        let key = self.proc_key(a);
        if self.proc_attached(&key).is_some() {
            self.real_start(a, key, and_resume);
        } else {
            self.request_process(a, key, and_resume);
        }
    }

    pub(crate) fn request_process(&mut self, a: ActivityToken, key: ProcKey, is_top: bool) {
        if self.procs.contains_key(&key) {
            return; // already starting (or running)
        }
        self.resume_ops += 1;
        let package = self.rec(a).info.package_name().to_string();
        self.procs.insert(
            key.clone(),
            Process { key: key.clone(), pid: None, app: None, requested_at: self.now, ever_launched: false },
        );
        self.push(Effect::StartProcess {
            process_name: key.name,
            uid: key.uid,
            package,
            for_activity: a,
            is_top,
        });
    }

    /// `ActivityTaskSupervisor.realStartActivityLocked`.
    fn real_start(&mut self, a: ActivityToken, key: ProcKey, and_resume: bool) -> bool {
        if self.any_pausing() {
            return false;
        }
        let tid = self.rec(a).task.expect("in task");
        if and_resume {
            // Pause the existing resumed activity of the task first.
            let other = self
                .task(tid)
                .activities
                .iter()
                .rev()
                .copied()
                .find(|x| *x != a && self.rec(*x).state == ActivityState::Resumed);
            if let Some(o) = other {
                let ul = self.user_leaving;
                self.start_pausing(o, Some(a), ul);
                return false;
            }
        }
        let app = self.proc_attached(&key).expect("process attached");
        self.resume_ops += 1;
        let (pid, include_ctrl) = {
            let p = self.procs.get_mut(&key).unwrap();
            let inc = !p.ever_launched;
            p.ever_launched = true;
            (p.pid.unwrap_or(-1), inc)
        };
        let now = self.now;
        let visible = self.rec(a).visible_requested;
        let is_forward = self.forward || self.rec(a).is_forward;
        {
            let r = self.rec_mut(a);
            r.launch_count += 1;
            r.last_launch_time = now;
            r.has_been_launched = true;
            r.app = Some(key.clone());
            r.app_stopped = false;
        }
        let cfg = self.task_config_for(a);
        self.rec_mut(a).last_reported_config = Some(cfg.clone());
        let r = self.rec(a);
        let (pending_results, pending_new_intents) = if and_resume {
            (r.results.iter().map(|p| p.info.clone()).collect(), r.new_intents.clone())
        } else {
            (vec![], vec![])
        };
        let then = if and_resume {
            FinalState::Resume { is_forward, send_compat_fake_focus: false }
        } else if visible {
            FinalState::Pause
        } else {
            FinalState::Stop
        };
        let launch = LaunchActivity {
            app,
            pid,
            token: a,
            task: tid,
            intent: r.intent.clone(),
            info: r.info.clone(),
            saved_state: r.saved_state,
            pending_results,
            pending_new_intents,
            is_forward,
            referrer: Some(r.launched_from_package.clone()),
            config: cfg,
            launch_count: r.launch_count,
            include_client_controller: include_ctrl,
            then,
        };
        self.push(Effect::Launch(Box::new(launch)));
        if and_resume {
            self.set_state(a, ActivityState::Resumed);
            self.complete_resume(a);
        } else if visible {
            self.set_state(a, ActivityState::Paused);
        } else {
            self.set_state(a, ActivityState::Stopping);
        }
        true
    }

    // =====================================================================================
    // pause
    // =====================================================================================

    /// `TaskFragment.startPausing` for the resumed activity `prev`.
    pub(crate) fn start_pausing(&mut self, prev: ActivityToken, resuming: Option<ActivityToken>, user_leaving: bool) {
        if self.rec(prev).state != ActivityState::Resumed {
            return;
        }
        self.set_state(prev, ActivityState::Pausing);
        self.resume_ops += 1;
        if !self.rec(prev).finishing && self.rec(prev).is_no_history() && !self.no_history.contains(&prev) {
            self.no_history.push(prev);
        }
        if let Some(t) = self.rec(prev).task {
            let now = self.now;
            self.task_mut(t).last_active_time = now;
        }
        // The previous top resumed activity loses the top state before it is paused.
        self.update_top_resumed();
        // `TaskFragment.startPausing`: the previous activity may enter picture-in-picture instead of just pausing
        // (auto-enter, `PauseActivityItem.autoEnteringPip`); then the pause is sent by the entry itself.
        let auto_pip = !self.rec(prev).finishing && self.rec(prev).enter_pip_on_task_switch && self.maybe_auto_pip(prev, resuming, user_leaving);
        let can_pip = self.check_enter_pip_state(prev, user_leaving);
        let pause_immediately = !auto_pip
            && !can_pip
            && resuming.map(|r| self.rec(r).info.has_flag(info_flags::RESUME_WHILE_PAUSING)).unwrap_or(false);
        let finishing = self.rec(prev).finishing;
        if auto_pip {
            // the activity was moved to the pinned task and the Pause item (autoEnteringPip) was sent by `enter_pip`
            if self.app_of(prev).is_some() {
                let now = self.now;
                self.rec_mut(prev).pause_deadline = Some(now + timeouts::PAUSE_TIMEOUT);
            } else {
                self.set_state(prev, ActivityState::Paused);
            }
        } else if let Some(app) = self.app_of(prev) {
            self.push(Effect::Pause { app, token: prev, finishing, user_leaving, pause_immediately, auto_entering_pip: false });
            let now = self.now;
            self.rec_mut(prev).pause_deadline = Some(now + timeouts::PAUSE_TIMEOUT);
            if pause_immediately {
                self.rec_mut(prev).pause_deadline = None;
                self.complete_pause(prev);
            }
        } else {
            self.set_state(prev, ActivityState::Paused);
            self.no_history.retain(|x| *x != prev);
        }
    }

    /// `TaskFragment.completePause` (the "resume next" part is the settle loop).
    fn complete_pause(&mut self, prev: ActivityToken) {
        let was_stopping = self.rec(prev).state == ActivityState::Stopping;
        self.rec_mut(prev).pause_deadline = None;
        // `completePause`: `prev.supportsEnterPipOnTaskSwitch = false`
        self.rec_mut(prev).enter_pip_on_task_switch = false;
        self.set_state(prev, ActivityState::Paused);
        if self.rec(prev).finishing {
            self.complete_finishing(prev, false);
        } else if self.attached(prev) {
            if was_stopping {
                self.set_state(prev, ActivityState::Stopping);
            } else if !self.rec(prev).visible_requested {
                self.add_to_stopping(prev, true, false);
            }
        } else {
            self.no_history.retain(|x| *x != prev);
        }
    }

    /// `ActivityRecord.activityPaused(timeout)`.
    fn handle_activity_paused(&mut self, a: ActivityToken, _timeout: bool) {
        let Some(tid) = self.rec(a).task else { return };
        let _ = tid;
        self.rec_mut(a).pause_deadline = None;
        if self.rec(a).state == ActivityState::Pausing {
            self.complete_pause(a);
        }
    }

    // =====================================================================================
    // stopping / idle
    // =====================================================================================

    /// `ActivityRecord.addToStopping`.
    pub(crate) fn add_to_stopping(&mut self, a: ActivityToken, schedule_idle: bool, idle_delayed: bool) {
        if !self.stopping.contains(&a) {
            self.stopping.push(a);
            self.mutations += 1;
        }
        let task_len = self.rec(a).task.map(|t| self.task(t).activities.len()).unwrap_or(0);
        let force_idle = self.stopping.len() > timeouts::MAX_STOPPING_TO_FORCE
            || (self.is_root_of_task(a) && task_len <= 1);
        if schedule_idle || force_idle {
            if !idle_delayed {
                self.idle_now = true;
            } else {
                let now = self.now;
                self.rec_mut(a).idle_deadline = Some(now + timeouts::IDLE_TIMEOUT);
            }
        }
    }

    /// `ActivityTaskSupervisor.activityIdleInternal`.
    pub(crate) fn activity_idle_internal(&mut self, r: Option<ActivityToken>, _from_timeout: bool, process_pausing: bool) {
        if let Some(r) = r {
            if let Some(rec) = self.records.get_mut(&r) {
                rec.idle_deadline = None;
                rec.idle = true;
            }
        }
        self.process_stopping_and_finishing(r, process_pausing);
        self.trim_recents_on_idle();
    }

    /// `ActivityTaskSupervisor.processStoppingAndFinishingActivities`.
    fn process_stopping_and_finishing(&mut self, launched: Option<ActivityToken>, process_pausing: bool) {
        let mut ready: Vec<ActivityToken> = Vec::new();
        let list = std::mem::take(&mut self.stopping);
        let mut keep = Vec::new();
        for s in list {
            if !self.records.contains_key(&s) {
                continue;
            }
            if !process_pausing && self.rec(s).state == ActivityState::Pausing {
                // Defer: reschedule a delayed idle for it.
                if let Some(l) = launched {
                    if let Some(rec) = self.records.get_mut(&l) {
                        rec.idle_deadline = Some(self.now + timeouts::IDLE_TIMEOUT);
                    }
                }
                keep.push(s);
                continue;
            }
            ready.push(s);
        }
        // Entries added while we were iterating (none) would be appended after `keep`.
        keep.extend(std::mem::take(&mut self.stopping));
        self.stopping = keep;
        self.mutations += 1;
        for r in ready {
            if !self.in_history(r) {
                continue;
            }
            if self.rec(r).finishing {
                self.destroy_if_possible(r);
            } else {
                self.stop_if_possible(r);
            }
        }
        let fin = std::mem::take(&mut self.finishing_list);
        for r in fin {
            if self.in_history(r) {
                self.destroy_immediately(r);
            }
        }
    }

    /// `ActivityRecord.stopIfPossible`.
    fn stop_if_possible(&mut self, a: ActivityToken) {
        if self.rec(a).finishing {
            return;
        }
        if self.rec(a).is_no_history() {
            // (We never "sleep": the shell hides tasks instead.)
            if self.finish_if_possible(a, RESULT_CANCELED, None, "stop-no-history") != FinishResult::Cancelled {
                return;
            }
        }
        let Some(app) = self.app_of(a) else { return };
        // Only a paused/started activity can be stopped (a duplicate request from the stopping
        // list, or one racing with a pause in flight, is dropped; `complete_pause` re-queues it).
        if !matches!(self.rec(a).state, ActivityState::Paused | ActivityState::Started) {
            return;
        }
        self.set_state(a, ActivityState::Stopping);
        self.push(Effect::Stop { app, token: a });
        let now = self.now;
        self.rec_mut(a).stop_deadline = Some(now + timeouts::STOP_TIMEOUT);
    }

    // =====================================================================================
    // finish / destroy
    // =====================================================================================

    pub(crate) fn make_finishing(&mut self, a: ActivityToken) {
        let r = self.rec_mut(a);
        if !r.finishing {
            r.finishing = true;
            self.mutations += 1;
        }
    }

    /// `ActivityRecord.finishIfPossible`.
    pub(crate) fn finish_if_possible(
        &mut self,
        a: ActivityToken,
        result_code: i32,
        result_data: Option<Intent>,
        _reason: &str,
    ) -> FinishResult {
        if !self.records.contains_key(&a) || self.rec(a).finishing || !self.in_history(a) {
            return FinishResult::Cancelled;
        }
        let tid = self.rec(a).task.unwrap();
        self.no_history.retain(|x| *x != a);
        self.make_finishing(a);
        // Propagate CLEAR_WHEN_TASK_RESET to the activity above.
        if let Some(next) = self.activity_above(a) {
            if self.rec(a).intent.flags & flags::CLEAR_WHEN_TASK_RESET != 0 {
                self.rec_mut(next).intent.flags |= flags::CLEAR_WHEN_TASK_RESET;
            }
        }
        self.finish_activity_results(a, result_code, result_data);
        if self.rec(a).visible_requested {
            self.set_visibility(a, false);
        }
        self.forward = false;
        let st = self.rec(a).state;
        let _ = tid;
        if st == ActivityState::Resumed {
            let task_pausing = self
                .task(self.rec(a).task.unwrap())
                .activities
                .iter()
                .any(|x| self.rec(*x).state == ActivityState::Pausing);
            if !task_pausing {
                self.start_pausing(a, None, false);
            }
            FinishResult::Requested
        } else if st != ActivityState::Pausing {
            let removed = self.complete_finishing(a, true).is_none();
            if removed { FinishResult::Removed } else { FinishResult::Requested }
        } else {
            FinishResult::Requested
        }
    }

    /// `ActivityRecord.completeFinishing`. Returns `Some(a)` while the record is still around,
    /// `None` when it has been removed from history.
    pub(crate) fn complete_finishing(&mut self, a: ActivityToken, _update_visibility: bool) -> Option<ActivityToken> {
        assert!(self.rec(a).finishing && self.rec(a).state != ActivityState::Resumed);
        if self.rec(a).state == ActivityState::Pausing {
            return Some(a);
        }
        let is_current_visible = self.rec(a).visible_requested
            || matches!(self.rec(a).state, ActivityState::Paused | ActivityState::Started);
        let tid = self.rec(a).task.unwrap();
        // The activity that will be on top once this one is gone: same task first, else the
        // focused task's top.
        let next = self.next_running_after(a, tid);
        let next_not_yet_visible = next
            .map(|n| !(self.rec(n).visible_requested && on_screen(self.rec(n).state)))
            .unwrap_or(false);
        let mut removed = false;
        if is_current_visible {
            if next_not_yet_visible {
                self.add_to_stopping(a, false, false);
                self.set_state(a, ActivityState::Stopping);
                // Safety net (deliberately different): if the next activity never reports idle
                // (or never resumes), the finishing one is still destroyed after the idle timeout.
                let now = self.now;
                let r = self.rec_mut(a);
                if r.idle_deadline.is_none() {
                    r.idle_deadline = Some(now + timeouts::IDLE_TIMEOUT);
                }
            } else if self.add_to_finishing_and_wait_for_idle(a) {
                // Something else is becoming resumed; destroyed on the next idle.
            } else {
                removed = self.destroy_if_possible(a);
            }
        } else {
            self.add_to_finishing_and_wait_for_idle(a);
            removed = self.destroy_if_possible(a);
        }
        if removed { None } else { Some(a) }
    }

    fn next_running_after(&self, a: ActivityToken, tid: TaskId) -> Option<ActivityToken> {
        if let Some(n) = self
            .task(tid)
            .activities
            .iter()
            .rev()
            .copied()
            .find(|x| *x != a && !self.rec(*x).finishing)
        {
            return Some(n);
        }
        for t in self.tasks_top_down() {
            if t == tid {
                continue;
            }
            if self.task(t).visible {
                if let Some(n) = self.top_running(t) {
                    return Some(n);
                }
            }
        }
        None
    }

    /// `ActivityRecord.addToFinishingAndWaitForIdle`; true if the resume pass did something.
    fn add_to_finishing_and_wait_for_idle(&mut self, a: ActivityToken) -> bool {
        self.set_state(a, ActivityState::Finishing);
        if !self.finishing_list.contains(&a) {
            self.finishing_list.push(a);
        }
        // Safety net (deliberately different): destroyed after the idle timeout even if no idle
        // report ever comes.
        let now = self.now;
        if let Some(r) = self.records.get_mut(&a) {
            if r.idle_deadline.is_none() {
                r.idle_deadline = Some(now + timeouts::IDLE_TIMEOUT);
            }
        }
        let before = self.resume_ops;
        self.pass();
        self.resume_ops != before
    }

    /// `ActivityRecord.destroyIfPossible`. Returns whether the record was removed from history.
    pub(crate) fn destroy_if_possible(&mut self, a: ActivityToken) -> bool {
        self.pause_before_destroy(a);
        self.set_state(a, ActivityState::Finishing);
        self.stopping.retain(|x| *x != a);
        self.make_finishing(a);
        self.destroy_immediately(a)
    }

    /// Destroying a resumed activity (singleInstance replacement, ...): the client cycles through
    /// onPause/onStop by itself (`TransactionExecutor.cycleToPath`); we tell it explicitly.
    fn pause_before_destroy(&mut self, a: ActivityToken) {
        if self.rec(a).state == ActivityState::Resumed {
            if let Some(app) = self.app_of(a) {
                let finishing = self.rec(a).finishing;
                self.push(Effect::Pause { app, token: a, finishing, user_leaving: false, pause_immediately: true, auto_entering_pip: false });
            }
            self.set_state(a, ActivityState::Paused);
        }
    }

    /// `ActivityRecord.destroyImmediately`. Returns whether the record was removed from history.
    pub(crate) fn destroy_immediately(&mut self, a: ActivityToken) -> bool {
        if !self.records.contains_key(&a) {
            return false;
        }
        if matches!(self.rec(a).state, ActivityState::Destroying | ActivityState::Destroyed) {
            return false;
        }
        self.pause_before_destroy(a);
        // cleanUp(false, false)
        self.finishing_list.retain(|x| *x != a);
        self.stopping.retain(|x| *x != a);
        self.remove_timeouts(a);
        if self.rec(a).visible_requested {
            self.set_visibility(a, false);
        }
        let finishing = self.rec(a).finishing;
        if let Some(app) = self.app_of(a) {
            self.push(Effect::Destroy { app, token: a, finishing });
            if finishing {
                self.set_state(a, ActivityState::Destroying);
                let now = self.now;
                self.rec_mut(a).destroy_deadline = Some(now + timeouts::DESTROY_TIMEOUT);
                false
            } else {
                self.set_state(a, ActivityState::Destroyed);
                self.rec_mut(a).app = None;
                false
            }
        } else if finishing {
            self.remove_from_history(a);
            true
        } else {
            self.set_state(a, ActivityState::Destroyed);
            false
        }
    }

    pub(crate) fn remove_timeouts(&mut self, a: ActivityToken) {
        let r = self.rec_mut(a);
        r.pause_deadline = None;
        r.stop_deadline = None;
        r.destroy_deadline = None;
        r.idle_deadline = None;
    }

    /// `ActivityRecord.removeFromHistory`: the record is gone for good.
    pub(crate) fn remove_from_history(&mut self, a: ActivityToken) {
        if !self.records.contains_key(&a) {
            return;
        }
        self.finish_activity_results(a, RESULT_CANCELED, None);
        self.make_finishing(a);
        self.remove_timeouts(a);
        self.stopping.retain(|x| *x != a);
        self.finishing_list.retain(|x| *x != a);
        self.no_history.retain(|x| *x != a);
        let tid = self.rec(a).task;
        self.set_state(a, ActivityState::Destroyed);
        if self.top_resumed == Some(a) {
            self.top_resumed = None;
        }
        if self.last_reported_top == Some(a) {
            self.last_reported_top = None;
        }
        if self.waiting_top_lost == Some(a) {
            self.waiting_top_lost = None;
            self.top_lost_deadline = None;
        }
        self.records.remove(&a);
        self.mutations += 1;
        if let Some(t) = tid {
            self.push(Effect::ActivityRemoved { token: a, task: t });
            let task = self.task_mut(t);
            task.activities.retain(|x| *x != a);
            let empty = task.activities.is_empty() && !task.clearing_to_reuse;
            if empty {
                self.task_became_empty(t);
            } else {
                self.push(Effect::TaskChanged { task: t });
            }
        }
    }

    /// `ActivityRecord.destroyed` (client `activityDestroyed`).
    pub fn activity_destroyed(&mut self, token: ActivityToken) -> Result<(), TaskError> {
        let Some(r) = self.records.get(&token) else { return Ok(()) };
        if !matches!(r.state, ActivityState::Destroying | ActivityState::Destroyed) {
            return Err(TaskError::IllegalState(format!(
                "Reported destroyed for activity that is not destroying: {token:?}"
            )));
        }
        self.do_destroyed(token);
        self.settle();
        Ok(())
    }

    fn do_destroyed(&mut self, a: ActivityToken) {
        self.rec_mut(a).destroy_deadline = None;
        if self.in_history(a) {
            self.remove_from_history(a);
        }
    }

    // =====================================================================================
    // results and new intents
    // =====================================================================================

    /// Who gets the result of `a` when it finishes: the package of the activity that started it for a result, and the uid of `a` (the one whose
    /// result intent may carry `FLAG_GRANT_*_URI_PERMISSION`). `None` when nobody waits for a result.
    pub fn result_target(&self, a: ActivityToken) -> Option<(String, Uid)> {
        let r = self.records.get(&a)?;
        let to = self.records.get(&r.result_to?)?;
        Some((to.component.package.clone(), r.info.uid))
    }

    /// `ActivityRecord.finishActivityResults`.
    pub(crate) fn finish_activity_results(&mut self, a: ActivityToken, result_code: i32, data: Option<Intent>) {
        if let Some(obs) = self.result_observer.clone() {
            let r = self.rec(a);
            obs(&crate::manager::ActivityResultEvent { component: r.component.clone(), intent: r.intent.clone(), result_code, data: data.clone() });
        }
        let (to, who, code, uid) = {
            let r = self.rec(a);
            (r.result_to, r.result_who.clone(), r.request_code, r.info.uid)
        };
        if let Some(to) = to {
            if self.records.contains_key(&to) {
                let info = ResultInfo { result_who: who, request_code: code, result_code, data, caller_uid: uid };
                if self.rec(to).state == ActivityState::Resumed && self.attached(to) {
                    // Sent asynchronously so the receiver does not see it before `a` paused.
                    self.posted.push(Posted::Result { target: to, from: Some(a), info });
                } else {
                    self.add_result(to, Some(a), info);
                }
            }
            self.rec_mut(a).result_to = None;
        }
        let r = self.rec_mut(a);
        r.results.clear();
        r.new_intents.clear();
        r.saved_state = None;
        r.have_state = false;
    }

    pub(crate) fn add_result(&mut self, to: ActivityToken, from: Option<ActivityToken>, info: ResultInfo) {
        if let Some(r) = self.records.get_mut(&to) {
            r.results.push(PendingResult { from, info });
            self.mutations += 1;
        }
    }

    /// `ActivityRecord.removeResultsLocked`.
    pub(crate) fn remove_results(&mut self, to: ActivityToken, from: ActivityToken, who: &Option<String>, code: i32) {
        if let Some(r) = self.records.get_mut(&to) {
            r.results.retain(|p| {
                !(p.from == Some(from) && p.info.result_who == *who && p.info.request_code == code)
            });
        }
    }

    /// `ActivityRecord.sendResult` (cancellations and posted results).
    pub(crate) fn send_result(&mut self, to: ActivityToken, who: Option<String>, code: i32, result_code: i32, data: Option<Intent>, caller_uid: Uid) {
        let info = ResultInfo { result_who: who, request_code: code, result_code, data, caller_uid };
        self.deliver_result(to, None, info);
    }

    fn deliver_result(&mut self, to: ActivityToken, from: Option<ActivityToken>, info: ResultInfo) {
        if !self.records.contains_key(&to) {
            return;
        }
        if self.rec(to).state == ActivityState::Resumed {
            if let Some(app) = self.app_of(to) {
                self.push(Effect::ActivityResult { app, token: to, results: vec![info] });
                return;
            }
        }
        self.add_result(to, from, info);
    }

    /// `ActivityRecord.deliverNewIntentLocked`.
    pub(crate) fn deliver_new_intent(&mut self, a: ActivityToken, intent: Intent, referrer: &str) {
        let ri = ReferrerIntent { intent, referrer: Some(referrer.to_string()) };
        let st = self.rec(a).state;
        if matches!(st, ActivityState::Resumed | ActivityState::Paused) {
            if let Some(app) = self.app_of(a) {
                self.push(Effect::NewIntent { app, token: a, intents: vec![ri], resume: st == ActivityState::Resumed });
                return;
            }
        }
        self.rec_mut(a).new_intents.push(ri);
        self.mutations += 1;
    }

    // =====================================================================================
    // top resumed activity (focus)
    // =====================================================================================

    /// `ActivityTaskSupervisor.updateTopResumedActivityIfNeeded` (legacy: wait for the previous
    /// top to release before telling the next one).
    pub(crate) fn update_top_resumed(&mut self) {
        let new_top = self
            .focused_task()
            .and_then(|t| self.top_running(t))
            .filter(|a| self.rec(*a).state == ActivityState::Resumed);
        if new_top == self.top_resumed {
            return;
        }
        // Ask the previous top to release the top state.
        self.schedule_top_loss();
        self.top_resumed = new_top;
        self.schedule_top_gain();
        self.mutations += 1;
    }

    fn schedule_top_loss(&mut self) {
        let Some(prev) = self.last_reported_top else { return };
        if self.waiting_top_lost.is_some() {
            return;
        }
        if !self.records.contains_key(&prev) {
            self.last_reported_top = None;
            return;
        }
        let ok = self.attached(prev)
            && !matches!(self.rec(prev).state, ActivityState::Destroying | ActivityState::Destroyed);
        if ok {
            let app = self.app_of(prev).unwrap();
            self.push(Effect::TopResumedChange { app, token: prev, on_top: false });
            self.top_lost_deadline = Some(self.now + timeouts::TOP_RESUMED_STATE_LOSS_TIMEOUT);
            self.waiting_top_lost = Some(prev);
            self.last_reported_top = None;
        }
    }

    fn schedule_top_gain(&mut self) {
        if let Some(top) = self.top_resumed {
            if self.waiting_top_lost.is_none() {
                if let Some(app) = self.app_of(top) {
                    self.push(Effect::TopResumedChange { app, token: top, on_top: true });
                    self.last_reported_top = Some(top);
                }
            }
        }
    }

    fn handle_top_resumed_released(&mut self, a: Option<ActivityToken>, timeout: bool) {
        let Some(w) = self.waiting_top_lost else { return };
        if !timeout && a != Some(w) {
            return;
        }
        self.waiting_top_lost = None;
        self.top_lost_deadline = None;
        self.schedule_top_gain();
        self.mutations += 1;
    }

    // =====================================================================================
    // timers
    // =====================================================================================

    /// Advance the clock to `now` (ms, monotonic) and fire everything that is due, in deadline
    /// order (ties: pause, stop, destroy, idle, top-lost, process start; then record creation
    /// order). Call before delivering any input that happened at `now`.
    pub fn tick(&mut self, now: u64) {
        if now > self.now {
            self.now = now;
        }
        let now = self.now;
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
        enum Kind {
            Pause,
            Stop,
            Destroy,
            Idle,
            TopLost,
            ProcStart,
        }
        for _ in 0..10_000 {
            let mut due: Vec<(u64, Kind, u64, Option<ActivityToken>, Option<ProcKey>)> = Vec::new();
            for r in self.records.values() {
                if let Some(d) = r.pause_deadline.filter(|d| *d <= now) {
                    due.push((d, Kind::Pause, r.seq, Some(r.token), None));
                }
                if let Some(d) = r.stop_deadline.filter(|d| *d <= now) {
                    due.push((d, Kind::Stop, r.seq, Some(r.token), None));
                }
                if let Some(d) = r.destroy_deadline.filter(|d| *d <= now) {
                    due.push((d, Kind::Destroy, r.seq, Some(r.token), None));
                }
                if let Some(d) = r.idle_deadline.filter(|d| *d <= now) {
                    due.push((d, Kind::Idle, r.seq, Some(r.token), None));
                }
            }
            if let Some(d) = self.top_lost_deadline.filter(|d| *d <= now) {
                due.push((d, Kind::TopLost, 0, None, None));
            }
            for p in self.procs.values() {
                if p.app.is_none() && p.requested_at + timeouts::LAUNCH_TIMEOUT <= now {
                    due.push((p.requested_at + timeouts::LAUNCH_TIMEOUT, Kind::ProcStart, 0, None, Some(p.key.clone())));
                }
            }
            if due.is_empty() {
                break;
            }
            due.sort_by(|a, b| (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2)));
            let (_, kind, _, tok, key) = due.remove(0);
            match kind {
                Kind::Pause => {
                    let t = tok.unwrap();
                    self.rec_mut(t).pause_deadline = None;
                    self.handle_activity_paused(t, true);
                }
                Kind::Stop => {
                    let t = tok.unwrap();
                    self.do_activity_stopped(t, None);
                }
                Kind::Destroy => {
                    let t = tok.unwrap();
                    self.do_destroyed(t);
                }
                Kind::Idle => {
                    let t = tok.unwrap();
                    self.rec_mut(t).idle_deadline = None;
                    self.activity_idle_internal(Some(t), true, true);
                }
                Kind::TopLost => self.handle_top_resumed_released(None, true),
                Kind::ProcStart => {
                    let key = key.unwrap();
                    self.fail_process_start(&key);
                }
            }
            self.settle();
        }
        self.settle();
    }

    // =====================================================================================
    // IActivityClientController
    // =====================================================================================

    /// `activityIdle(token, config, stopProfiling)`.
    pub fn activity_idle(&mut self, token: ActivityToken) {
        if !self.records.contains_key(&token) {
            return;
        }
        self.activity_idle_internal(Some(token), false, false);
        self.settle();
    }

    /// `activityResumed(token, handleSplashScreenExit)`.
    pub fn activity_resumed(&mut self, token: ActivityToken) {
        if let Some(r) = self.records.get_mut(&token) {
            r.saved_state = None;
            r.have_state = false;
        }
    }

    /// `activityTopResumedStateLost(token)`.
    pub fn activity_top_resumed_state_lost(&mut self, token: ActivityToken) {
        self.handle_top_resumed_released(Some(token), false);
        self.settle();
    }

    /// `activityPaused(token)`.
    pub fn activity_paused(&mut self, token: ActivityToken) {
        if !self.records.contains_key(&token) {
            return;
        }
        self.handle_activity_paused(token, false);
        self.settle();
    }

    /// `activityStopped(token, state, persistentState, handoffActivityData, description)`:
    /// `state` is the saved instance state handle (`None` when the client had none).
    pub fn activity_stopped(&mut self, token: ActivityToken, state: Option<StateHandle>) {
        if !self.records.contains_key(&token) {
            return;
        }
        self.do_activity_stopped(token, state);
        self.settle();
    }

    fn do_activity_stopped(&mut self, a: ActivityToken, new_state: Option<StateHandle>) {
        if !self.records.contains_key(&a) {
            return;
        }
        self.rec_mut(a).stop_deadline = None;
        let st = self.rec(a).state;
        let is_stopping = st == ActivityState::Stopping;
        if !is_stopping && st != ActivityState::RestartingProcess {
            return;
        }
        if let Some(s) = new_state {
            let r = self.rec_mut(a);
            r.saved_state = Some(s);
            r.have_state = true;
            r.launch_count = 0;
        }
        if is_stopping {
            self.set_state(a, ActivityState::Stopped);
        }
        self.rec_mut(a).app_stopped = true;
    }

    /// `finishActivity(token, code, data, finishTask)`; returns whether the activity finished
    /// (`true` also for unknown tokens).
    pub fn finish_activity(&mut self, token: ActivityToken, result_code: i32, result_data: Option<Intent>, finish_task: i32) -> bool {
        if !self.in_history(token) {
            return true;
        }
        let tid = self.rec(token).task.unwrap();
        let root = self.root_activity(tid);
        let res;
        let finish_with_root = finish_task == finish_task::FINISH_TASK_WITH_ROOT_ACTIVITY;
        if finish_task == finish_task::FINISH_TASK_WITH_ACTIVITY || (finish_with_root && Some(token) == root) {
            self.remove_task_internal(tid, finish_with_root, "finish-activity");
            res = true;
        } else {
            self.finish_if_possible(token, result_code, result_data, "app-request");
            res = self.records.get(&token).map(|r| r.finishing).unwrap_or(true);
        }
        self.settle();
        res
    }

    /// `finishActivityAffinity(token)`: finish this activity and the contiguous ones below it with
    /// the same task affinity.
    pub fn finish_activity_affinity(&mut self, token: ActivityToken) -> bool {
        if !self.in_history(token) {
            return false;
        }
        let tid = self.rec(token).task.unwrap();
        let aff = self.rec(token).task_affinity.clone();
        let acts: Vec<ActivityToken> = self.task(tid).activities.clone();
        let idx = acts.iter().position(|x| *x == token).unwrap();
        for a in acts[..=idx].iter().rev().copied() {
            if !self.records.contains_key(&a) {
                continue;
            }
            if self.rec(a).task_affinity != aff {
                break;
            }
            self.finish_if_possible(a, RESULT_CANCELED, None, "request-affinity");
        }
        self.settle();
        true
    }

    /// `finishSubActivity(token, resultWho, requestCode)`.
    pub fn finish_sub_activity(&mut self, token: ActivityToken, result_who: Option<&str>, request_code: i32) {
        if !self.in_history(token) {
            return;
        }
        let tid = self.rec(token).task.unwrap();
        let acts: Vec<ActivityToken> = self.task(tid).activities.iter().rev().copied().collect();
        for a in acts {
            if !self.records.contains_key(&a) {
                continue;
            }
            let r = self.rec(a);
            if r.result_to == Some(token) && r.request_code == request_code && r.result_who.as_deref() == result_who {
                self.finish_if_possible(a, RESULT_CANCELED, None, "request-sub");
            }
        }
        self.settle();
    }

    /// `releaseActivityInstance(token)`: destroy a stopped, saved, invisible activity's instance.
    pub fn release_activity_instance(&mut self, token: ActivityToken) -> bool {
        if !self.in_history(token) {
            return false;
        }
        let r = self.rec(token);
        let destroyable = !r.finishing
            && self.attached(token)
            && r.state != ActivityState::Resumed
            && r.state != ActivityState::Pausing
            && r.have_state
            && r.app_stopped
            && !r.visible_requested;
        if !destroyable {
            return false;
        }
        self.destroy_immediately(token);
        let res = matches!(
            self.records.get(&token).map(|r| r.state),
            Some(ActivityState::Destroying | ActivityState::Destroyed) | None
        );
        self.settle();
        res
    }

    /// `navigateUpTo(token, destIntent, resolvedType, resultCode, resultData)`. `dest_info` is the
    /// resolved target of `dest_intent` (needed to start it when the parent is not in the task).
    pub fn navigate_up_to(
        &mut self,
        token: ActivityToken,
        dest_intent: Intent,
        dest_info: Option<ActivityInfo>,
        result_code: i32,
        result_data: Option<Intent>,
    ) -> Result<bool, TaskError> {
        if !self.in_history(token) || !self.attached(token) {
            return Ok(false);
        }
        let tid = self.rec(token).task.unwrap();
        let acts = self.task(tid).activities.clone();
        let idx = acts.iter().position(|x| *x == token).unwrap();
        let mut parent: Option<ActivityToken> = if idx > 0 { Some(acts[idx - 1]) } else { None };
        let mut found_parent_in_task = false;
        let dest = dest_intent.component.clone();
        if idx > 0 {
            if let Some(d) = &dest {
                let cand = acts[..idx].iter().rev().copied().find(|a| {
                    let i = &self.rec(*a).info;
                    i.component.package == d.package && i.component.class == d.class
                });
                if let Some(c) = cand {
                    parent = Some(c);
                    found_parent_in_task = true;
                }
            }
        }
        let mut rc = result_code;
        let mut rd = result_data;
        for a in acts[..=idx].iter().rev().copied() {
            if Some(a) == parent {
                break;
            }
            if !self.records.contains_key(&a) {
                continue;
            }
            self.finish_if_possible(a, rc, rd.take(), "navigate-up");
            rc = RESULT_CANCELED;
        }
        if let (Some(p), true) = (parent, found_parent_in_task) {
            let (pkg, uid) = {
                let r = self.rec(token);
                (r.info.package_name().to_string(), r.info.uid)
            };
            let mut req = StartRequest {
                caller: Caller::new(-1, uid, &pkg),
                launch_source: LaunchSource::Application,
                intent: dest_intent,
                info: dest_info,
                result_to: Some(p),
                result_who: None,
                request_code: -1,
                start_flags: 0,
                options: StartOptions::default(),
                in_task: None,
                user_id: self.rec(token).user_id,
            };
            req.launch_source = LaunchSource::Application;
            let res = self.start_activity(req)?;
            found_parent_in_task = res >= 0 && res < 100;
            if res == start::START_SUCCESS && self.records.contains_key(&p) {
                self.finish_if_possible(p, rc, rd.take(), "navigate-top");
            }
        }
        self.settle();
        Ok(found_parent_in_task)
    }

    /// `shouldUpRecreateTask(token, destAffinity)` (affinity is the raw manifest affinity).
    pub fn should_up_recreate_task(&self, token: ActivityToken, dest_affinity: &str) -> bool {
        let Some(r) = self.records.get(&token) else { return false };
        let Some(tid) = r.task else { return false };
        let aff = compute_task_affinity(dest_affinity, r.info.uid);
        let t = self.task(tid);
        if t.affinity.as_deref() != Some(aff.as_str()) {
            return true;
        }
        if self.is_root_of_task(token) && t.base_intent().map(|i| i.is_document()).unwrap_or(false) {
            // Finishing returns to the task below only if it has the same affinity.
            let below = self.z_index(tid).and_then(|i| if i > 0 { Some(self.z_order[i - 1]) } else { None });
            match below {
                None => return false,
                Some(b) => return t.affinity != self.task(b).affinity,
            }
        }
        false
    }

    /// `isTopOfTask(token)`.
    pub fn is_top_of_task(&self, token: ActivityToken) -> bool {
        match self.records.get(&token).and_then(|r| r.task) {
            Some(t) => self.top_non_finishing(t) == Some(token),
            None => false,
        }
    }

    /// `willActivityBeVisible(token)`.
    pub fn will_activity_be_visible(&self, token: ActivityToken) -> bool {
        let Some(r) = self.records.get(&token) else { return false };
        let Some(t) = r.task else { return false };
        !r.finishing && self.visible_set(t).contains(&token)
    }

    /// `getTaskForActivity(token, onlyRoot)`.
    pub fn get_task_for_activity(&self, token: ActivityToken, only_root: bool) -> TaskId {
        let Some(r) = self.records.get(&token) else { return INVALID_TASK_ID };
        let Some(t) = r.task else { return INVALID_TASK_ID };
        if only_root {
            return if self.is_root_of_task(token) { t } else { INVALID_TASK_ID };
        }
        t
    }

    /// `getCallingActivity(token)`: the component of the activity waiting for our result.
    pub fn get_calling_activity(&self, token: ActivityToken) -> Option<ComponentName> {
        let r = self.records.get(&token)?;
        if r.task.is_none() {
            return None;
        }
        let to = r.result_to?;
        self.records.get(&to).map(|t| t.intent.component.clone().unwrap_or_else(|| t.component.clone()))
    }

    /// `getCallingPackage(token)`.
    pub fn get_calling_package(&self, token: ActivityToken) -> Option<String> {
        let r = self.records.get(&token)?;
        let to = r.result_to?;
        self.records.get(&to).map(|t| t.info.package_name().to_string())
    }

    /// `getLaunchedFromUid(token)` (-1 if unknown).
    pub fn get_launched_from_uid(&self, token: ActivityToken) -> Uid {
        self.records.get(&token).map(|r| r.launched_from_uid).unwrap_or(INVALID_UID)
    }

    /// `getLaunchedFromPackage(token)`.
    pub fn get_launched_from_package(&self, token: ActivityToken) -> Option<String> {
        self.records.get(&token).map(|r| r.launched_from_package.clone())
    }

    /// `getActivityTokenBelow(token)`: the non-finishing activity below, if it has the same uid.
    pub fn get_activity_token_below(&self, token: ActivityToken) -> Option<ActivityToken> {
        let r = self.records.get(&token)?;
        let t = r.task?;
        let acts = &self.task(t).activities;
        let i = acts.iter().position(|x| *x == token)?;
        let below = acts[..i].iter().rev().copied().find(|a| !self.rec(*a).finishing)?;
        if self.rec(below).info.uid == r.info.uid { Some(below) } else { None }
    }

    /// `setRequestedOrientation(token, orientation)` (reported to the shell).
    pub fn set_requested_orientation(&mut self, token: ActivityToken, orientation: i32) {
        if let Some(r) = self.records.get_mut(&token) {
            if r.info.screen_orientation != orientation {
                r.info.screen_orientation = orientation;
                let t = r.task;
                if let Some(t) = t {
                    self.push(Effect::TaskChanged { task: t });
                }
            }
        }
    }

    /// `getRequestedOrientation(token)`.
    pub fn get_requested_orientation(&self, token: ActivityToken) -> i32 {
        self.records.get(&token).map(|r| r.info.screen_orientation).unwrap_or(orientation::UNSET)
    }

    /// `onBackPressed(token, callback)`. Root activity of a task launched by the shell with a MAIN
    /// intent: move the task to the back (keep it alive). Otherwise the default: ask the client to
    /// finish (`RequestFinish`, which comes back as `finish_activity`).
    pub fn on_back_pressed(&mut self, token: ActivityToken) {
        if !self.in_history(token) {
            return;
        }
        let tid = self.rec(token).task.unwrap();
        let root = self.root_activity(tid);
        if self.should_move_task_to_back(token, root) {
            self.move_activity_task_to_back(token, true);
            return;
        }
        self.push(Effect::RequestFinish { token });
    }

    /// `ActivityClientController.shouldMoveTaskToBack`.
    pub(crate) fn should_move_task_to_back(&self, r: ActivityToken, root: Option<ActivityToken>) -> bool {
        let Some(root) = root else { return false };
        if r != root {
            return false;
        }
        let rr = self.rec(r);
        let t = self.task(rr.task.unwrap());
        let is_base = t.real_activity.as_ref() == Some(&self.rec(root).component);
        if !is_base {
            return false;
        }
        let base_intent = &self.rec(root).intent;
        self.top_running(rr.task.unwrap()) == Some(r)
            && self.rec(root).launch_source == LaunchSource::Home
            && base_intent.is_main_intent()
    }

    /// `moveActivityTaskToBack(token, nonRoot)`: with `non_root == false` only works if `token` is
    /// the root of its task.
    pub fn move_activity_task_to_back(&mut self, token: ActivityToken, non_root: bool) -> bool {
        let tid = self.get_task_for_activity(token, !non_root);
        if tid == INVALID_TASK_ID {
            return false;
        }
        self.move_task_to_back_internal(tid)
    }

    /// `ActivityClientController.activityRefreshed/activityRelaunched/...`: acknowledgements that
    /// need no state here.
    pub fn activity_relaunched(&mut self, _token: ActivityToken) {}
}

/// `ActivityRecord.computeTaskAffinity`.
pub fn compute_task_affinity(affinity: &str, uid: Uid) -> String {
    let uid_str = uid.to_string();
    if !affinity.starts_with(&uid_str) { format!("{uid_str}:{affinity}") } else { affinity.to_string() }
}
