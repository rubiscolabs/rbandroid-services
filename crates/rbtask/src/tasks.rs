//! `Task`-level operations: identity (`setIntent`), attach/detach, move to front/back, clear top /
//! clear for reuse, `resetTaskIfNeeded` (`ResetTargetTaskHelper`), removal, shell inputs
//! (visibility, focus, configuration).

use crate::effects::*;
use crate::manager::*;
use crate::model::*;
use crate::starter::is_document_launches_into_existing;
use crate::types::*;

/// What to tell a live activity after its task configuration changed.
pub(crate) enum ConfigAction {
    None,
    Change(Configuration),
    Relaunch(Configuration),
}

impl TaskManager {
    // =====================================================================================
    // task identity
    // =====================================================================================

    /// `Task.setIntent(ActivityRecord)`: the identity only changes when the task has no intent yet
    /// or its root relinquishes the identity.
    pub(crate) fn set_task_intent(&mut self, tid: TaskId, r: ActivityToken) {
        let t = self.task(tid);
        let info = self.rec(r).info.clone();
        let update = if t.intent.is_none() {
            true
        } else if !t.never_relinquish_identity {
            t.effective_uid == SYSTEM_UID || t.effective_uid == info.uid
        } else {
            false
        };
        if update {
            let (uid, pkg, intent) = {
                let rr = self.rec(r);
                (rr.launched_from_uid, rr.launched_from_package.clone(), rr.intent.clone())
            };
            let t = self.task_mut(tid);
            t.calling_uid = uid;
            t.calling_package = pkg;
            self.set_task_intent_raw(tid, intent, info);
        }
    }

    /// `Task.setIntent(Intent, ActivityInfo)` (private).
    pub(crate) fn set_task_intent_raw(&mut self, tid: TaskId, intent: Intent, info: ActivityInfo) {
        let t = self.task_mut(tid);
        t.never_relinquish_identity = info.flags & info_flags::RELINQUISH_TASK_IDENTITY == 0;
        t.affinity = Some(info.task_affinity.clone());
        if t.intent.is_none() {
            t.root_affinity = t.affinity.clone();
        }
        t.effective_uid = info.uid;
        match &info.target_activity {
            None => {
                t.real_activity = intent.component.clone();
                t.intent = Some(intent.clone());
            }
            Some(target) => {
                t.real_activity = Some(ComponentName::new(info.package_name(), target));
                t.intent = Some(intent.clone());
            }
        }
        if intent.flags & flags::RESET_TASK_IF_NEEDED != 0 {
            t.root_was_reset = true;
        }
        t.user_id = info.uid / PER_USER_RANGE;
        if info.flags & info_flags::AUTO_REMOVE_FROM_RECENTS != 0 {
            t.auto_remove_recents = true;
        } else if intent.flags & (flags::NEW_DOCUMENT | flags::RETAIN_IN_RECENTS) == flags::NEW_DOCUMENT {
            t.auto_remove_recents = info.document_launch_mode == DocumentLaunchMode::None;
        } else {
            t.auto_remove_recents = false;
        }
        t.resize_mode = info.resize_mode;
        t.info = Some(info);
        if t.in_recents {
            // Re-added to recents once updated.
            let id = tid;
            self.recents_remove_list_only(id);
            self.recents_add(id);
        }
    }

    /// `Task.isSameIntentFilter`.
    pub(crate) fn task_is_same_intent_filter(&self, tid: TaskId, r: ActivityToken) -> bool {
        let t = self.task(tid);
        let Some(ti) = &t.intent else { return false };
        let rr = self.rec(r);
        let mut intent = rr.intent.clone();
        if t.real_activity.as_ref() == Some(&rr.component) {
            intent.component = ti.component.clone();
            intent.package = ti.package.clone();
        }
        intent.filter_equals(ti)
    }

    /// `Task.findActivityInHistory`.
    pub(crate) fn find_activity_in_history(&self, tid: TaskId, comp: &ComponentName, user: UserId) -> Option<ActivityToken> {
        self.task(tid)
            .activities
            .iter()
            .rev()
            .copied()
            .find(|a| {
                let r = self.rec(*a);
                !r.finishing && &r.component == comp && r.user_id == user
            })
    }

    /// `Task.moveActivityToFront`: true when the activity actually moved.
    pub(crate) fn move_activity_to_front(&mut self, a: ActivityToken) -> bool {
        let Some(tid) = self.rec(a).task else { return false };
        if self.top_non_finishing(tid) == Some(a) {
            return false;
        }
        let t = self.task_mut(tid);
        t.activities.retain(|x| *x != a);
        t.activities.push(a);
        self.mutations += 1;
        self.push(Effect::TaskChanged { task: tid });
        true
    }

    // =====================================================================================
    // hierarchy
    // =====================================================================================

    pub(crate) fn attach_task(&mut self, tid: TaskId, to_top: bool) {
        if self.task(tid).attached {
            return;
        }
        if to_top {
            self.z_order.push(tid);
        } else {
            self.z_order.insert(0, tid);
        }
        let t = self.task_mut(tid);
        t.attached = true;
        t.visible = to_top;
        self.mutations += 1;
        self.keep_pinned_on_top();
    }

    /// `Task.removeIfPossible` for an emptied task: leaves the hierarchy; stays alive (dormant)
    /// in recents unless it asks to be auto-removed.
    pub(crate) fn task_became_empty(&mut self, tid: TaskId) {
        let (auto, seen, attached, in_recents) = {
            let t = self.task(tid);
            (t.auto_remove_recents, t.has_been_visible, t.attached, t.in_recents)
        };
        if (auto || !seen) && in_recents {
            self.recents_remove_task(tid, false);
        }
        self.pinned_task_gone(tid);
        if attached {
            self.z_order.retain(|x| *x != tid);
            let t = self.task_mut(tid);
            t.attached = false;
            t.visible = false;
            self.push(Effect::TaskRemoved { task: tid });
        }
        self.mutations += 1;
        if !self.task(tid).in_recents && self.task(tid).activities.is_empty() {
            self.tasks.remove(&tid);
            self.hidden_tasks.retain(|x| *x != tid);
        }
    }

    /// `Task.moveToFront` + `RecentTasks.add` (`updateTaskMovement`): raise, focus, mark visible.
    pub(crate) fn move_task_to_front_internal(&mut self, tid: TaskId, _reason: &str) {
        if !self.task(tid).attached {
            return;
        }
        // The pinned task is always on top and cannot take focus (`moveFocusableActivityToTop`: not focusable).
        if self.task(tid).pip.is_some() {
            return;
        }
        // `Task.moveTaskToFront`: the activity of the task that was in front may enter PiP while it pauses
        let front = self.focused_task();
        if front != Some(tid) {
            self.enable_enter_pip_on_task_switch(front, false);
        }
        let was_top = self.z_order.last() == Some(&tid);
        let was_visible = self.task(tid).visible;
        if !was_top {
            self.z_order.retain(|x| *x != tid);
            self.z_order.push(tid);
            self.keep_pinned_on_top();
        }
        let now = self.now;
        let t = self.task_mut(tid);
        t.visible = true;
        t.last_active_time = now;
        if !was_top || !was_visible {
            self.mutations += 1;
            self.push(Effect::TaskToFront { task: tid });
        }
        if self.task(tid).in_recents {
            self.recents_add(tid);
        }
    }

    /// `Task.moveTaskToBack`: lower the task to the bottom and hide it (the app goes to the
    /// background; the shell decides what to show instead).
    pub(crate) fn move_task_to_back_internal(&mut self, tid: TaskId) -> bool {
        if !self.tasks.get(&tid).map(|t| t.attached).unwrap_or(false) {
            return false;
        }
        // The pinned task cannot be sent to the back (it has its own close / expand).
        if self.task(tid).pip.is_some() {
            return false;
        }
        self.user_leaving = true;
        self.forward = false;
        // `Task.moveTaskToBack`: the top activity of the task going away may enter PiP while it pauses
        if self.task(tid).visible {
            self.enable_enter_pip_on_task_switch(Some(tid), false);
        }
        self.z_order.retain(|x| *x != tid);
        self.z_order.insert(0, tid);
        self.task_mut(tid).visible = false;
        self.mutations += 1;
        self.push(Effect::TaskToBack { task: tid });
        self.settle();
        true
    }

    /// `Task.removeImmediately`: drop every activity without lifecycle (bulky task abort).
    pub(crate) fn remove_task_immediately(&mut self, tid: TaskId) {
        let acts = self.task(tid).activities.clone();
        for a in acts {
            if !self.records.contains_key(&a) {
                continue;
            }
            self.make_finishing(a);
            if let Some(app) = self.app_of(a) {
                if self.rec(a).state == ActivityState::Resumed {
                    // The client cycles through pause on its own; tell it explicitly.
                    self.push(Effect::Pause { app, token: a, finishing: true, user_leaving: false, pause_immediately: true, auto_entering_pip: false });
                }
                self.push(Effect::Destroy { app, token: a, finishing: true });
            }
            self.rec_mut(a).app = None;
            self.remove_from_history(a);
        }
        if self.tasks.contains_key(&tid) && self.task(tid).attached {
            self.task_became_empty(tid);
        }
    }

    // =====================================================================================
    // clear top / clear for reuse / reset
    // =====================================================================================

    /// `Task.performClearTaskForReuse`.
    pub(crate) fn perform_clear_task_for_reuse(&mut self, tid: TaskId) {
        self.task_mut(tid).clearing_to_reuse = true;
        self.remove_activities(tid, "clear-task-all");
        if let Some(t) = self.tasks.get_mut(&tid) {
            t.clearing_to_reuse = false;
        }
    }

    /// `Task.removeActivities`: finish (resumed/visible ones) or destroy every activity, bottom up.
    pub(crate) fn remove_activities(&mut self, tid: TaskId, reason: &str) {
        let acts: Vec<ActivityToken> = self
            .task(tid)
            .activities
            .iter()
            .rev()
            .copied()
            .filter(|a| !self.rec(*a).finishing)
            .collect();
        for a in acts.into_iter().rev() {
            if !self.records.contains_key(&a) || self.rec(a).finishing {
                continue;
            }
            let r = self.rec(a);
            if r.state == ActivityState::Resumed || r.visible_requested {
                self.finish_if_possible(a, RESULT_CANCELED, None, reason);
            } else {
                self.destroy_if_possible(a);
            }
        }
    }

    /// `Task.performClearTop`: finish everything above the existing instance of `new_r`'s
    /// component. Returns the instance and how many activities were finished.
    pub(crate) fn perform_clear_top(&mut self, tid: TaskId, new_r: ActivityToken, launch_flags: u32) -> (Option<ActivityToken>, usize) {
        self.task_mut(tid).clearing_to_reuse = true;
        let comp = self.rec(new_r).component.clone();
        let user = self.rec(new_r).user_id;
        let mut count = 0;
        let result = match self.find_activity_in_history(tid, &comp, user) {
            None => None,
            Some(r) => {
                let acts: Vec<ActivityToken> = self.task(tid).activities.iter().rev().copied().collect();
                for a in acts {
                    if a == r {
                        break;
                    }
                    if self.records.contains_key(&a) && !self.rec(a).finishing {
                        count += 1;
                        self.finish_if_possible(a, RESULT_CANCELED, None, "clear-task-stack");
                    }
                }
                if self.rec(r).info.launch_mode == LaunchMode::Multiple
                    && launch_flags & flags::SINGLE_TOP == 0
                    && !is_document_launches_into_existing(launch_flags)
                    && !self.rec(r).finishing
                {
                    self.finish_if_possible(r, RESULT_CANCELED, None, "clear-task-top");
                }
                Some(r)
            }
        };
        if let Some(t) = self.tasks.get_mut(&tid) {
            t.clearing_to_reuse = false;
        }
        (result, count)
    }

    /// `Task.resetTaskIfNeeded`.
    pub(crate) fn reset_task_if_needed(&mut self, task_top: ActivityToken, new_activity: ActivityToken) -> ActivityToken {
        let force_reset = self.rec(new_activity).info.flags & info_flags::CLEAR_TASK_ON_LAUNCH != 0;
        let target = self.rec(task_top).task.unwrap();
        self.task_mut(target).clearing_to_reuse = true;
        self.reset_target_task_helper(target, force_reset);
        if let Some(t) = self.tasks.get_mut(&target) {
            t.clearing_to_reuse = false;
        }
        if self.tasks.contains_key(&target) {
            if let Some(nt) = self.top_non_finishing(target) {
                return nt;
            }
        }
        task_top
    }

    fn finish_all(&mut self, list: &mut Vec<ActivityToken>, reason: &str) {
        while !list.is_empty() {
            let p = list.remove(0);
            if !self.records.contains_key(&p) || self.rec(p).finishing {
                continue;
            }
            self.finish_if_possible(p, RESULT_CANCELED, None, reason);
        }
    }

    pub(crate) fn reparent_activity(&mut self, a: ActivityToken, to: TaskId, position: usize) {
        let Some(from) = self.rec(a).task else { return };
        if from == to {
            return;
        }
        self.task_mut(from).activities.retain(|x| *x != a);
        let t = self.task_mut(to);
        let pos = position.min(t.activities.len());
        t.activities.insert(pos, a);
        self.rec_mut(a).task = Some(to);
        self.mutations += 1;
        self.push(Effect::ActivityMoved { token: a, from, to });
        self.push(Effect::TaskChanged { task: to });
        if self.task(from).activities.is_empty() && !self.task(from).clearing_to_reuse {
            self.task_became_empty(from);
        } else {
            self.push(Effect::TaskChanged { task: from });
        }
    }

    /// `ResetTargetTaskHelper.process`.
    fn reset_target_task_helper(&mut self, target: TaskId, force_reset: bool) {
        let mut pending_reparent: Vec<ActivityToken> = Vec::new();
        let mut target_found = false;
        let mut reparent_position: Option<usize> = None;
        for tid in self.tasks_top_down() {
            if !self.tasks.contains_key(&tid) {
                continue;
            }
            let Some(root) = self.root_activity(tid) else { continue };
            let is_target = tid == target;
            if is_target {
                target_found = true;
            }
            let mut all: Vec<ActivityToken> = Vec::new();
            let mut result: Vec<ActivityToken> = Vec::new();
            let acts: Vec<ActivityToken> = self.task(tid).activities.iter().rev().copied().collect();
            for r in acts {
                if r == root {
                    break;
                }
                if !self.records.contains_key(&r) {
                    continue;
                }
                all.push(r);
                let (finish_on_launch, allow_reparent, clear_when_reset, has_result_to, r_aff, launch_mode, r_comp) = {
                    let rr = self.rec(r);
                    (
                        rr.info.flags & info_flags::FINISH_ON_TASK_LAUNCH != 0,
                        rr.info.flags & info_flags::ALLOW_TASK_REPARENTING != 0,
                        rr.intent.flags & flags::CLEAR_WHEN_TASK_RESET != 0,
                        rr.result_to.is_some(),
                        rr.task_affinity.clone(),
                        rr.info.launch_mode,
                        rr.intent.component.clone(),
                    )
                };
                if is_target {
                    if !finish_on_launch && !clear_when_reset {
                        if has_result_to {
                            result.push(r);
                            continue;
                        }
                        if allow_reparent && self.task(tid).affinity.as_deref() != Some(r_aff.as_str()) {
                            pending_reparent.push(r);
                            continue;
                        }
                    }
                    if force_reset || finish_on_launch || clear_when_reset {
                        if clear_when_reset {
                            let mut a = all.clone();
                            self.finish_all(&mut a, "clearWhenTaskReset");
                        } else {
                            result.push(r);
                            self.finish_all(&mut result, "reset-task");
                        }
                        result.clear();
                    } else {
                        result.clear();
                    }
                } else if has_result_to {
                    result.push(r);
                } else if target_found
                    && allow_reparent
                    && self.task(target).affinity.is_some()
                    && self.task(target).affinity.as_deref() == Some(r_aff.as_str())
                {
                    result.push(r);
                    if force_reset || finish_on_launch {
                        self.finish_all(&mut result, "move-affinity");
                        continue;
                    }
                    let pos = *reparent_position.get_or_insert(self.task(target).activities.len());
                    for p in std::mem::take(&mut result) {
                        self.reparent_activity(p, target, pos);
                    }
                    // A singleTop activity moved on top of another instance replaces it.
                    if launch_mode == LaunchMode::SingleTop {
                        if let Some(p) = self.activity_below(r) {
                            if self.rec(p).intent.component == r_comp {
                                self.finish_if_possible(p, RESULT_CANCELED, None, "replace");
                            }
                        }
                    }
                }
            }
        }
        // processPendingReparentActivities
        for r in pending_reparent {
            if !self.records.contains_key(&r) {
                continue;
            }
            let bottom = self.z_order.first().copied();
            let aff = self.rec(r).task_affinity.clone();
            let mut dest = None;
            if let Some(b) = bottom {
                if self.task(b).affinity.as_deref() == Some(aff.as_str()) {
                    dest = Some(b);
                }
            }
            let dest = match dest {
                Some(d) => d,
                None => self.create_affinity_task(r),
            };
            self.reparent_activity(r, dest, 0);
            if self.tasks.contains_key(&dest) {
                self.recents_add(dest);
            }
        }
    }

    /// `reuseOrCreateTask(r.info, null /*intent*/, toTop=false)` + `affinityIntent = r.intent`: a
    /// background task holding activities moved out of another task by affinity.
    fn create_affinity_task(&mut self, r: ActivityToken) -> TaskId {
        let id = self.next_task_id;
        self.next_task_id += 1;
        let cfg = self.cfg.default_configuration.clone();
        let now = self.now;
        let mut t = Task::new(id, cfg, now);
        let rr = self.rec(r);
        t.affinity = Some(rr.info.task_affinity.clone());
        t.root_affinity = t.affinity.clone();
        t.affinity_intent = Some(rr.intent.clone());
        t.user_id = rr.user_id;
        t.effective_uid = rr.info.uid;
        t.resize_mode = rr.info.resize_mode;
        t.calling_uid = rr.launched_from_uid;
        t.calling_package = rr.launched_from_package.clone();
        t.info = Some(rr.info.clone());
        let (aff, rz, user) = (t.affinity.clone(), t.resize_mode != resize_mode::UNRESIZEABLE, t.user_id);
        self.tasks.insert(id, t);
        self.attach_task(id, false);
        self.push(Effect::TaskCreated { task: id, real_activity: None, affinity: aff, resizeable: rz, user_id: user });
        id
    }

    // =====================================================================================
    // removal
    // =====================================================================================

    /// `ActivityTaskSupervisor.removeTask`.
    pub(crate) fn remove_task_internal(&mut self, tid: TaskId, remove_from_recents: bool, reason: &str) {
        let Some(t) = self.tasks.get_mut(&tid) else { return };
        if t.in_remove_task {
            return;
        }
        t.in_remove_task = true;
        // `Task.clearPinnedTaskIfNeed`
        self.clear_pinned_child(tid);
        self.remove_activities(tid, reason);
        if remove_from_recents && self.tasks.contains_key(&tid) && self.task(tid).in_recents {
            self.recents_remove_task(tid, false);
        }
        if let Some(t) = self.tasks.get_mut(&tid) {
            t.in_remove_task = false;
            let (empty, attached, in_recents) = (t.activities.is_empty(), t.attached, t.in_recents);
            if empty && attached {
                self.task_became_empty(tid);
            } else if empty && !attached && !in_recents {
                self.tasks.remove(&tid);
                self.hidden_tasks.retain(|x| *x != tid);
            }
        }
        self.push(Effect::TaskChanged { task: tid });
    }

    /// `IActivityTaskManager.removeTask(taskId)`: finish everything in the task and drop it from
    /// recents. Returns false for an unknown task.
    pub fn remove_task(&mut self, task_id: TaskId) -> bool {
        let Some(tid) = self.any_task(task_id) else { return false };
        self.remove_task_internal(tid, true, "remove-task");
        self.settle();
        true
    }

    /// `AppTaskImpl.setExcludeFromRecents(exclude)`: sets or clears `FLAG_ACTIVITY_EXCLUDE_FROM_RECENTS` on the task's
    /// base intent. `false` for an unknown task (the caller turns it into `IllegalArgumentException`).
    pub fn set_task_exclude_from_recents(&mut self, task_id: TaskId, exclude: bool) -> bool {
        let Some(tid) = self.any_task(task_id) else { return false };
        if let Some(i) = self.tasks.get_mut(&tid).and_then(|t| t.base_intent_mut()) {
            if exclude {
                i.flags |= flags::EXCLUDE_FROM_RECENTS;
            } else {
                i.flags &= !flags::EXCLUDE_FROM_RECENTS;
            }
        }
        self.push(Effect::TaskChanged { task: tid });
        self.settle();
        true
    }

    // =====================================================================================
    // shell inputs
    // =====================================================================================

    /// `IActivityTaskManager.moveTaskToFront(app, pkg, taskId, flags, options)`.
    pub fn move_task_to_front(&mut self, task_id: TaskId, flags: i32) -> bool {
        let Some(tid) = self.any_task(task_id) else { return false };
        if !self.task(tid).attached || self.top_running(tid).is_none() {
            return false;
        }
        // Already the focused task and on top: nothing moves, nothing pauses, nobody is "leaving" (a desktop window raises its task on every
        // pointer press; that must not look like a focus change to the app or its input method).
        if self.focused_task() == Some(tid) && self.z_order.last() == Some(&tid) {
            return true;
        }
        self.user_leaving = flags & move_task::NO_USER_ACTION == 0;
        self.move_task_to_front_internal(tid, "moveTaskToFront");
        self.settle();
        true
    }

    /// `moveTaskToBack` (shell: minimise): the task goes to the bottom and becomes invisible.
    pub fn move_task_to_back(&mut self, task_id: TaskId) -> bool {
        self.move_task_to_back_internal(task_id)
    }

    /// `setFocusedTask(taskId)`: the shell focused this window. Raises it and marks it visible
    /// (no `TaskToFront` effect when it was already on top and visible).
    pub fn set_focused_task(&mut self, task_id: TaskId) -> bool {
        let Some(tid) = self.any_task(task_id) else { return false };
        if !self.task(tid).attached {
            return false;
        }
        self.move_task_to_front_internal(tid, "setFocusedTask");
        self.settle();
        true
    }

    /// Shell input: the window of `task` is now shown (`true`) or hidden/occluded/minimised
    /// (`false`). Hidden tasks pause then stop their activities; shown tasks resume or restart them.
    pub fn set_task_visible(&mut self, task_id: TaskId, visible: bool) -> bool {
        let Some(t) = self.tasks.get_mut(&task_id) else { return false };
        if !t.attached {
            return false;
        }
        if t.visible != visible {
            t.visible = visible;
            self.mutations += 1;
            if !visible {
                self.user_leaving = true;
                self.forward = false;
                // the shell hides the window of the user's app: it may enter PiP while it pauses
                if self.task(task_id).pip.is_none() {
                    self.enable_enter_pip_on_task_switch(Some(task_id), false);
                }
            }
        }
        self.settle();
        true
    }

    /// Shell input: reorder the whole z-order (bottom to top). Unknown/detached ids are ignored,
    /// attached tasks not listed keep their relative order below the listed ones.
    pub fn set_task_order(&mut self, bottom_to_top: &[TaskId]) {
        let listed: Vec<TaskId> = bottom_to_top.iter().copied().filter(|t| self.z_order.contains(t)).collect();
        let mut rest: Vec<TaskId> = self.z_order.iter().copied().filter(|t| !listed.contains(t)).collect();
        rest.extend(listed);
        if rest != self.z_order {
            self.z_order = rest;
            self.mutations += 1;
            self.keep_pinned_on_top();
            self.settle();
        }
    }

    // =====================================================================================
    // configuration
    // =====================================================================================

    pub(crate) fn task_config_for(&self, a: ActivityToken) -> Configuration {
        match self.rec(a).task {
            Some(t) => self.task(t).config.clone(),
            None => self.cfg.default_configuration.clone(),
        }
    }

    /// Compare the configuration last reported to the activity with its task's now.
    pub(crate) fn config_action(&mut self, a: ActivityToken) -> ConfigAction {
        let cfg = self.task_config_for(a);
        let r = self.rec(a);
        let Some(last) = r.last_reported_config.clone() else { return ConfigAction::None };
        if last == cfg {
            return ConfigAction::None;
        }
        let diff = last.diff(&cfg);
        let handled = r.info.config_changes | config_bits::WINDOW_CONFIGURATION;
        self.rec_mut(a).last_reported_config = Some(cfg.clone());
        if diff & !handled != 0 {
            ConfigAction::Relaunch(cfg)
        } else {
            ConfigAction::Change(cfg)
        }
    }

    pub(crate) fn apply_config_to_task(&mut self, tid: TaskId) {
        let acts: Vec<ActivityToken> = self.task(tid).activities.clone();
        for a in acts {
            if !self.records.contains_key(&a) || self.rec(a).finishing {
                continue;
            }
            let st = self.rec(a).state;
            if !matches!(
                st,
                ActivityState::Started | ActivityState::Resumed | ActivityState::Pausing | ActivityState::Paused
            ) {
                continue;
            }
            // Invisible activities pick the change up when they become visible again.
            if !self.rec(a).visible_requested {
                continue;
            }
            let Some(app) = self.app_of(a) else { continue };
            match self.config_action(a) {
                ConfigAction::None => {}
                ConfigAction::Change(config) => self.push(Effect::ConfigChange { app, token: a, config }),
                ConfigAction::Relaunch(config) => {
                    let (pr, pi) = {
                        let r = self.rec(a);
                        (r.results.iter().map(|p| p.info.clone()).collect(), r.new_intents.clone())
                    };
                    // an activity that is auto-entering PiP is still resumed as far as the client knows (its PauseActivityItem follows)
                    let then = if st == ActivityState::Resumed || (st == ActivityState::Pausing && self.rec(a).auto_entering_pip) {
                        FinalState::Resume { is_forward: false, send_compat_fake_focus: false }
                    } else {
                        FinalState::Pause
                    };
                    self.push(Effect::Relaunch {
                        app,
                        token: a,
                        config,
                        pending_results: pr,
                        pending_new_intents: pi,
                        then,
                    });
                    let r = self.rec_mut(a);
                    r.results.clear();
                    r.new_intents.clear();
                }
            }
        }
    }

    /// Shell input: the window of `task` was resized / its windowing mode changed.
    pub fn set_task_configuration(&mut self, task_id: TaskId, config: Configuration) {
        let Some(t) = self.tasks.get_mut(&task_id) else { return };
        let mut config = config;
        if t.pip.is_some() {
            // the shell resizing the PiP window does not change its windowing mode
            config.windowing_mode = crate::pip::WINDOWING_MODE_PINNED;
        }
        if t.config == config {
            return;
        }
        t.config = config;
        self.apply_config_to_task(task_id);
        self.settle();
    }

    /// What tasks created from now on start with; running tasks are left alone (the caller sets each one's configuration, see
    /// `rbsvc_task::TaskService::set_display_layout`: one change per task instead of a density change followed by a resize).
    pub fn set_new_task_configuration(&mut self, config: Configuration) {
        self.cfg.default_configuration = config;
    }

    /// Global configuration change (locale, night mode, font scale, density): applied to every task.
    pub fn set_default_configuration(&mut self, config: Configuration) {
        self.cfg.default_configuration = config.clone();
        let ids: Vec<TaskId> = self.tasks.keys().copied().collect();
        for id in ids {
            let t = self.task_mut(id);
            t.config.locale = config.locale.clone();
            t.config.night = config.night;
            t.config.font_scale_pct = config.font_scale_pct;
            t.config.density_dpi = config.density_dpi;
            self.apply_config_to_task(id);
        }
        self.settle();
    }
}
