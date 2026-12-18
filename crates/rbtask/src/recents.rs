//! `RecentTasks`: MRU list of tasks, trimming and the `getRecentTasks` / `getTasks` queries.

use crate::effects::*;
use crate::manager::*;
use crate::types::*;

impl TaskManager {
    /// `RecentTasks.add(task)`.
    pub(crate) fn recents_add(&mut self, tid: TaskId) {
        if !self.tasks.contains_key(&tid) {
            return;
        }
        // Quick case: already at the top.
        if self.recents.first() == Some(&tid) && self.task(tid).in_recents {
            return;
        }
        if self.task(tid).in_recents {
            if let Some(idx) = self.recents.iter().position(|x| *x == tid) {
                // Slightly less quick case: just move it (`findIndexToAdd`).
                let to = self.find_index_to_add(tid);
                self.recents.remove(idx);
                let to = to.min(self.recents.len());
                self.recents.insert(to, tid);
                if idx != 0 || to != 0 {
                    self.push(Effect::RecentsChanged);
                }
                return;
            }
        }
        let removed_idx = self.remove_for_add_task(tid);
        let _ = removed_idx;
        self.task_mut(tid).in_recents = true;
        self.hidden_tasks.retain(|x| *x != tid);
        self.recents.insert(0, tid);
        self.push(Effect::RecentsChanged);
        self.trim_recents();
    }

    /// `RecentTasks.findIndexToAdd`: after the tasks that are higher in z-order.
    fn find_index_to_add(&self, tid: TaskId) -> usize {
        let mut idx = 0;
        let zt = self.z_index(tid);
        for (i, other) in self.recents.iter().enumerate() {
            if *other == tid {
                break;
            }
            let o = self.task(*other);
            if !o.attached {
                break;
            }
            if self.top_running(*other).is_none() {
                continue;
            }
            if zt > self.z_index(*other) {
                break;
            }
            idx = i + 1;
        }
        idx
    }

    /// `RecentTasks.removeForAddTask`: drop the similar task the new one replaces.
    fn remove_for_add_task(&mut self, tid: TaskId) -> Option<usize> {
        self.hidden_tasks.retain(|x| *x != tid);
        let idx = self.find_remove_index_for_add_task(tid)?;
        let removed = self.recents.remove(idx);
        if removed != tid {
            self.task_mut(removed).in_recents = false;
            if !self.task(removed).activities.is_empty() {
                // A non-empty task replaced by a new one is no longer managed by recents but
                // must not dangle.
                self.hidden_tasks.insert(0, removed);
            } else if !self.task(removed).attached {
                self.tasks.remove(&removed);
            }
            self.push(Effect::RecentsChanged);
        }
        Some(idx)
    }

    /// `RecentTasks.findRemoveIndexForAddTask`.
    fn find_remove_index_for_add_task(&self, tid: TaskId) -> Option<usize> {
        let task = self.task(tid);
        let intent = task.intent.as_ref();
        let document = intent.map(|i| i.is_document()).unwrap_or(false);
        let mut max_recents = task.max_recents - 1;
        for (i, t) in self.recents.iter().enumerate() {
            if *t == tid {
                continue;
            }
            let o = self.task(*t);
            if o.user_id != task.user_id {
                continue;
            }
            let tr_intent = o.intent.as_ref();
            let same_affinity = task.affinity.is_some() && task.affinity == o.affinity;
            let same_intent = match (intent, tr_intent) {
                (Some(a), Some(b)) => a.filter_equals(b),
                _ => false,
            };
            let f = intent.map(|i| i.flags).unwrap_or(0);
            let multi_allowed = f & (flags::NEW_TASK | flags::NEW_DOCUMENT) != 0 && f & flags::MULTIPLE_TASK != 0;
            let tr_is_document = tr_intent.map(|i| i.is_document()).unwrap_or(false);
            let both_documents = document && tr_is_document;
            if !same_affinity && !same_intent && !both_documents {
                continue;
            }
            if both_documents {
                let same_activity = task.real_activity.is_some() && task.real_activity == o.real_activity;
                if !same_activity {
                    continue;
                } else if max_recents > 0 {
                    max_recents -= 1;
                    if !same_intent || multi_allowed {
                        continue;
                    }
                }
            } else if document || tr_is_document {
                continue;
            } else if multi_allowed {
                continue;
            }
            return Some(i);
        }
        None
    }

    /// Trim to the global maximum: the oldest tasks are removed (their activities finished), as
    /// `RecentTasks.trimInactiveRecentTasks` + `onRecentTaskRemoved(wasTrimmed)`.
    pub(crate) fn trim_recents(&mut self) {
        while self.recents.len() > self.cfg.max_recent_tasks {
            let t = self.recents.pop().unwrap();
            self.task_mut(t).in_recents = false;
            self.push(Effect::RecentsChanged);
            // wasTrimmed: remove the active task as well.
            if self.task(t).activities.is_empty() {
                if !self.task(t).attached {
                    self.tasks.remove(&t);
                }
            } else {
                self.remove_task_internal(t, false, "recent-task-trimmed");
            }
        }
    }

    pub(crate) fn trim_recents_on_idle(&mut self) {
        self.trim_recents();
    }

    /// Remove from the list only (keeps `in_recents` consistent for callers that re-add).
    pub(crate) fn recents_remove_list_only(&mut self, tid: TaskId) {
        self.recents.retain(|x| *x != tid);
        if let Some(t) = self.tasks.get_mut(&tid) {
            t.in_recents = false;
        }
    }

    /// `RecentTasks.remove(task)`.
    pub(crate) fn recents_remove_task(&mut self, tid: TaskId, _was_trimmed: bool) {
        if !self.recents.contains(&tid) {
            return;
        }
        self.recents_remove_list_only(tid);
        self.push(Effect::RecentsChanged);
        if let Some(t) = self.tasks.get(&tid) {
            if t.activities.is_empty() && !t.attached {
                self.tasks.remove(&tid);
            }
        }
    }

    /// `RecentTasks.isVisibleRecentTask` (+ `isInVisibleRange`): `n` is the count of visible tasks
    /// so far including this one.
    fn is_in_visible_range(&self, tid: TaskId, n: usize, with_excluded: bool) -> bool {
        let t = self.task(tid);
        if !with_excluded {
            let excluded = t.base_intent().map(|i| i.flags & flags::EXCLUDE_FROM_RECENTS != 0).unwrap_or(false);
            if excluded {
                // Only the one currently on screen is kept.
                return t.attached && t.visible && self.top_running(tid).is_some();
            }
        }
        let min = self.cfg.min_num_visible_recent_tasks;
        if min >= 0 && (n as i32) <= min {
            return true;
        }
        let max = self.cfg.max_num_visible_recent_tasks;
        if max >= 0 {
            return (n as i32) <= max;
        }
        if self.cfg.active_tasks_session_ms > 0 {
            let inactive = self.now.saturating_sub(t.last_active_time);
            if inactive <= self.cfg.active_tasks_session_ms {
                return true;
            }
            return false;
        }
        true
    }

    /// `IActivityTaskManager.getRecentTasks(maxNum, flags, userId)`.
    pub fn get_recent_tasks(&self, max_num: usize, flags: i32) -> Vec<RecentTaskInfo> {
        let with_excluded = flags & recent::WITH_EXCLUDED != 0;
        let mut res = Vec::new();
        let mut num_visible = 0usize;
        for tid in &self.recents {
            let t = self.task(*tid);
            num_visible += 1;
            if !self.is_in_visible_range(*tid, num_visible, with_excluded) {
                continue;
            }
            if res.len() >= max_num {
                continue;
            }
            // A task with no activities left is only listed if it can still be restarted.
            if t.auto_remove_recents && self.top_non_finishing(*tid).is_none() {
                continue;
            }
            if flags & recent::IGNORE_UNAVAILABLE != 0 && t.base_intent().is_none() {
                continue;
            }
            let top = self.top_non_finishing(*tid).map(|a| self.rec(a).component.clone());
            res.push(RecentTaskInfo {
                task_id: *tid,
                running: t.attached && !t.activities.is_empty(),
                base_intent: t.base_intent().cloned(),
                base_activity: t.real_activity.clone(),
                top_activity: top,
                affinity: t.affinity.clone(),
                num_activities: t.activities.iter().filter(|a| !self.rec(**a).finishing).count(),
                last_active_time: t.last_active_time,
                resizeable: t.resize_mode != resize_mode::UNRESIZEABLE,
            });
        }
        res
    }

    /// `IActivityTaskManager.getTasks(maxNum)`: running (attached) tasks, top of z-order first.
    pub fn get_tasks(&self, max_num: usize) -> Vec<RunningTaskInfo> {
        let focused = self.focused_task();
        self.tasks_top_down()
            .into_iter()
            .take(max_num)
            .map(|tid| {
                let t = self.task(tid);
                let live: Vec<_> = t.activities.iter().filter(|a| !self.rec(**a).finishing).collect();
                RunningTaskInfo {
                    task_id: tid,
                    base_activity: t.real_activity.clone(),
                    top_activity: self.top_non_finishing(tid).map(|a| self.rec(a).component.clone()),
                    num_activities: live.len(),
                    num_running: live.len(),
                    visible: t.visible,
                    focused: focused == Some(tid),
                    last_active_time: t.last_active_time,
                    windowing_mode: t.config.windowing_mode,
                }
            })
            .collect()
    }

    /// `removeAllVisibleRecentTasks()`: remove every task `getRecentTasks` would list.
    pub fn remove_all_visible_recent_tasks(&mut self) {
        let ids: Vec<TaskId> = self.get_recent_tasks(usize::MAX, 0).into_iter().map(|t| t.task_id).collect();
        for id in ids {
            if self.tasks.contains_key(&id) {
                self.remove_task_internal(id, true, "remove-all-visible-recents");
            }
        }
        self.settle();
    }
}
