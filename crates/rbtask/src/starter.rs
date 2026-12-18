//! `ActivityStarter`: the `startActivity` decision procedure.
//!
//! Follows `ActivityStarter.executeRequest` / `startActivityInner` / `computeLaunchingTaskFlags` /
//! `resolveReusableTask` / `recycleTask` / `complyActivityFlags` / `deliverToCurrentTopIfNeeded`
//! (Android 16 QPR2). Task-level helpers (clear top, reset task, ...) are in [`crate::tasks`].

use crate::lifecycle::compute_task_affinity;
use crate::manager::*;
use crate::model::*;
use crate::pip::PictureInPictureParams;
use crate::types::*;

/// Mutable state of one start (`ActivityStarter`'s `m*` fields).
pub(crate) struct Start {
    pub r: ActivityToken,
    pub source: Option<ActivityToken>,
    pub launch_flags: u32,
    pub launch_mode: LaunchMode,
    pub do_resume: bool,
    pub in_task: Option<TaskId>,
    pub adding_to_task: bool,
    pub moved_to_front: bool,
    pub moved_to_top_activity: Option<ActivityToken>,
    pub not_top: Option<ActivityToken>,
    pub start_flags: i32,
    pub intent_delivered: bool,
    pub options: StartOptions,
    /// `avoidMoveToFront()`: do not raise/focus the target task.
    pub avoid_move: bool,
}

/// `ActivityStarter.isDocumentLaunchesIntoExisting`.
pub(crate) fn is_document_launches_into_existing(flags: u32) -> bool {
    flags & flags::NEW_DOCUMENT != 0 && flags & flags::MULTIPLE_TASK == 0
}

fn same_app(a: Uid, b: Uid) -> bool {
    a % PER_USER_RANGE == b % PER_USER_RANGE
}

impl TaskManager {
    /// `IActivityTaskManager.startActivity` (+ `startActivityAsUser`): start `req.intent`.
    ///
    /// Returns an `ActivityManager.START_*` code, or the exception the binder method throws.
    pub fn start_activity(&mut self, req: StartRequest) -> Result<i32, TaskError> {
        let res = self.start_activity_impl(req);
        self.settle();
        res
    }

    /// `startActivities`: each request in order (`ActivityStartController.startActivities`), the
    /// first failure aborts the rest.
    pub fn start_activities(&mut self, reqs: Vec<StartRequest>) -> Result<i32, TaskError> {
        let mut last = start::START_SUCCESS;
        for r in reqs {
            last = self.start_activity_impl(r)?;
            if last < 0 {
                break;
            }
        }
        self.settle();
        Ok(last)
    }

    fn check_component_permission(&self, permission: Option<&str>, pid: Pid, uid: Uid, owning_uid: Uid, exported: bool) -> bool {
        if uid == ROOT_UID || uid == SYSTEM_UID {
            return true;
        }
        if (FIRST_ISOLATED_UID..=LAST_ISOLATED_UID).contains(&(uid % PER_USER_RANGE)) {
            return false;
        }
        if owning_uid >= 0 && same_app(uid, owning_uid) {
            return true;
        }
        if !exported {
            return false;
        }
        match permission {
            None => true,
            Some(p) => self.policy.check_permission(p, pid, uid),
        }
    }

    /// `ActivityTaskSupervisor.checkStartAnyActivityPermission` (component part). Returns the
    /// `SecurityException` message when denied.
    fn check_start_permission(&self, req: &StartRequest, info: &ActivityInfo) -> Option<String> {
        let c = &req.caller;
        if c.uid == SYSTEM_UID || c.uid == ROOT_UID {
            return None;
        }
        if self.policy.check_permission("android.permission.START_ANY_ACTIVITY", c.pid, c.uid) {
            return None;
        }
        if !self.check_component_permission(info.permission.as_deref(), c.pid, c.uid, info.uid, info.exported) {
            let intent = req.intent.component.as_ref().map(|c| c.flatten_to_short_string()).unwrap_or_default();
            let msg = if !info.exported {
                format!(
                    "Permission Denial: starting {intent} from pid={}, uid={} not exported from uid {}",
                    c.pid, c.uid, info.uid
                )
            } else {
                format!(
                    "Permission Denial: starting {intent} from pid={}, uid={} requires {}",
                    c.pid,
                    c.uid,
                    info.permission.clone().unwrap_or_default()
                )
            };
            return Some(msg);
        }
        None
    }

    fn start_activity_impl(&mut self, req: StartRequest) -> Result<i32, TaskError> {
        use start::*;
        let mut source = req.result_to.filter(|t| self.in_history(*t));
        let mut result_record: Option<ActivityToken> = None;
        let mut result_who = req.result_who.clone();
        let mut request_code = req.request_code;
        if let Some(s) = source {
            if request_code >= 0 && !self.rec(s).finishing {
                result_record = Some(s);
            }
        }
        let mut calling_package = req.caller.package.clone();
        if req.intent.flags & flags::FORWARD_RESULT != 0 {
            if let Some(s) = source {
                // Transfer the result target from the source activity to the new one.
                if request_code >= 0 {
                    return Ok(START_FORWARD_AND_REQUEST_CONFLICT);
                }
                result_record = self.rec(s).result_to.filter(|t| self.in_history(*t));
                result_who = self.rec(s).result_who.clone();
                request_code = self.rec(s).request_code;
                self.rec_mut(s).result_to = None;
                if let Some(rr) = result_record {
                    self.remove_results(rr, s, &result_who, request_code);
                }
                if self.rec(s).launched_from_uid == req.caller.uid {
                    calling_package = self.rec(s).launched_from_package.clone();
                }
            }
        }
        let mut err = START_SUCCESS;
        if req.intent.component.is_none() {
            err = START_INTENT_NOT_RESOLVED;
        }
        if err == START_SUCCESS && req.info.is_none() {
            err = START_CLASS_NOT_FOUND;
        }
        if err != START_SUCCESS {
            if let Some(rr) = result_record {
                self.send_result(rr, result_who, request_code, RESULT_CANCELED, None, INVALID_UID);
            }
            return Ok(err);
        }
        let mut info = req.info.clone().unwrap();
        if let Some(msg) = self.check_start_permission(&req, &info) {
            if let Some(rr) = result_record {
                self.send_result(rr, result_who, request_code, RESULT_CANCELED, None, INVALID_UID);
            }
            return Err(TaskError::Security(msg));
        }
        // ActivityRecord constructor.
        info.task_affinity = compute_task_affinity(&info.task_affinity, info.uid);
        let mut intent = req.intent.clone();
        if info.flags & info_flags::EXCLUDE_FROM_RECENTS != 0 {
            intent.flags |= flags::EXCLUDE_FROM_RECENTS;
        }
        let component = intent.component.clone().unwrap();
        let (token, seq) = self.alloc_token();
        let now = self.now;
        let rec = ActivityRecord {
            token,
            seq,
            task: None,
            task_affinity: info.task_affinity.clone(),
            user_id: info.uid / PER_USER_RANGE,
            intent,
            component,
            state: ActivityState::Initializing,
            finishing: false,
            launched_from_uid: req.caller.uid,
            launched_from_package: calling_package,
            launch_source: req.launch_source,
            result_to: result_record,
            result_who,
            request_code,
            results: vec![],
            new_intents: vec![],
            saved_state: None,
            have_state: true,
            state_not_needed: info.flags & info_flags::STATE_NOT_NEEDED != 0,
            has_been_launched: false,
            launch_count: 0,
            last_launch_time: now,
            app: None,
            visible_requested: false,
            idle: false,
            delayed_resume: false,
            app_stopped: false,
            is_forward: true,
            last_reported_config: None,
            pause_deadline: None,
            stop_deadline: None,
            destroy_deadline: None,
            idle_deadline: None,
            pip_args: PictureInPictureParams::default(),
            enter_pip_on_task_switch: false,
            pause_pending_for_pip: false,
            pip_disallowed_until: 0,
            auto_entering_pip: false,
            should_dock_big_overlays: false,
            launch_into_pip: false,
            info,
        };
        self.records.insert(token, rec);
        source = source.filter(|s| self.records.contains_key(s));
        let res = self.start_activity_inner(token, source, req.start_flags, req.options.clone(), req.in_task, req.caller.uid);
        // Records that were not added to a task (delivered to an existing activity) are dropped.
        if self.records.get(&token).map(|r| r.task.is_none()).unwrap_or(false) {
            self.records.remove(&token);
        }
        res
    }

    /// `ActivityStarter.adjustLaunchFlagsToDocumentMode`.
    fn adjust_launch_flags_to_document_mode(&self, r: ActivityToken, launch_single_instance: bool, launch_single_task: bool, mut f: u32) -> u32 {
        let info = &self.rec(r).info;
        if f & flags::NEW_DOCUMENT != 0 && (launch_single_instance || launch_single_task) {
            f &= !(flags::NEW_DOCUMENT | flags::MULTIPLE_TASK);
        } else {
            match info.document_launch_mode {
                DocumentLaunchMode::None => {}
                DocumentLaunchMode::IntoExisting | DocumentLaunchMode::Always => f |= flags::NEW_DOCUMENT,
                DocumentLaunchMode::Never => {
                    if info.launch_mode == LaunchMode::SingleInstancePerTask {
                        if f & flags::NEW_DOCUMENT != 0 {
                            f &= !(flags::NEW_DOCUMENT | flags::MULTIPLE_TASK);
                        }
                    } else {
                        f &= !(flags::NEW_DOCUMENT | flags::MULTIPLE_TASK);
                    }
                }
            }
        }
        f
    }

    fn top_running_non_delayed(&self, task: TaskId, not_top: Option<ActivityToken>) -> Option<ActivityToken> {
        self.task(task)
            .activities
            .iter()
            .rev()
            .copied()
            .find(|a| !self.rec(*a).delayed_resume && Some(*a) != not_top && !self.rec(*a).finishing)
    }

    /// `ActivityStarter.startActivityInner` (+ `setInitialState`).
    fn start_activity_inner(
        &mut self,
        r: ActivityToken,
        source: Option<ActivityToken>,
        start_flags: i32,
        options: StartOptions,
        in_task_req: Option<TaskId>,
        _calling_uid: Uid,
    ) -> Result<i32, TaskError> {
        use start::*;
        // ---- setInitialState
        let launch_mode = self.rec(r).info.launch_mode;
        let mut launch_flags = self.adjust_launch_flags_to_document_mode(
            r,
            launch_mode == LaunchMode::SingleInstance,
            launch_mode == LaunchMode::SingleTask,
            self.rec(r).intent.flags,
        );
        if launch_mode == LaunchMode::SingleInstancePerTask {
            launch_flags |= flags::NEW_TASK;
        }
        // sendNewTaskResultRequestIfNeeded
        if let Some(to) = self.rec(r).result_to {
            if launch_flags & flags::NEW_TASK != 0 {
                let (who, code) = (self.rec(r).result_who.clone(), self.rec(r).request_code);
                self.send_result(to, who, code, RESULT_CANCELED, None, INVALID_UID);
                self.rec_mut(r).result_to = None;
            }
        }
        if launch_flags & flags::NEW_DOCUMENT != 0 && self.rec(r).result_to.is_none() {
            launch_flags |= flags::NEW_TASK;
        }
        if launch_flags & flags::NEW_TASK != 0 && self.rec(r).info.document_launch_mode == DocumentLaunchMode::Always {
            launch_flags |= flags::MULTIPLE_TASK;
        }
        self.user_leaving = launch_flags & flags::NO_USER_ACTION == 0;
        let mut do_resume = true;
        if options.avoid_move_to_front {
            do_resume = false;
        }
        let not_top = if launch_flags & flags::PREVIOUS_IS_TOP != 0 { source } else { None };
        let mut in_task = in_task_req.filter(|t| self.tasks.get(t).map(|x| x.in_recents).unwrap_or(false));
        let mut sf = start_flags;
        if sf & START_FLAG_ONLY_IF_NEEDED != 0 {
            let mut checked = source;
            if checked.is_none() {
                if let Some(f) = self.focused_task() {
                    checked = self.top_running_non_delayed(f, not_top);
                }
            }
            if checked.map(|c| self.rec(c).component != self.rec(r).component).unwrap_or(true) {
                sf &= !START_FLAG_ONLY_IF_NEEDED;
            }
        }
        let _ = &mut in_task;
        let mut s = Start {
            r,
            source,
            launch_flags,
            launch_mode,
            do_resume,
            in_task,
            adding_to_task: false,
            moved_to_front: false,
            moved_to_top_activity: None,
            not_top,
            start_flags: sf,
            intent_delivered: false,
            avoid_move: options.avoid_move_to_front,
            options,
        };

        // ---- computeLaunchingTaskFlags
        self.compute_launching_task_flags(&mut s)?;
        self.rec_mut(r).intent.flags = s.launch_flags;

        let prev_top_task = self.focused_task();
        let reused_task = self.resolve_reusable_task(&s);
        let target_task = match reused_task {
            Some(t) => Some(t),
            None => self.compute_target_task(&mut s),
        };
        let new_task = target_task.is_none();

        // To prevent interruption of the user's current focus, a launch from an activity of a
        // visible (multi-window) task into that same task does not move it to the front.
        if let (Some(tt), Some(src)) = (target_task, s.source) {
            if self.rec(src).task == Some(tt) && self.task(tt).visible {
                s.avoid_move = true;
            }
        }

        // isAllowedToStart: the package must be known (a record without a component was rejected).
        if let Some(tt) = target_task {
            if self.task(tt).activities.len() > timeouts::MAX_TASK_WEIGHT {
                self.remove_task_immediately(tt);
                return Ok(START_ABORTED);
            }
        }

        let target_top = if new_task { None } else { self.top_non_finishing(target_task.unwrap()) };
        if let Some(top) = target_top {
            let tt = target_task.unwrap();
            // Removes the existing singleInstance activity in another task while launching a
            // singleInstance activity on the source's task.
            if s.launch_mode == LaunchMode::SingleInstance {
                if let Some(src) = s.source {
                    if self.rec(src).task == Some(tt) {
                        let (intent, info) = (self.rec(r).intent.clone(), self.rec(r).info.clone());
                        if let Some(act) = self.find_activity(&intent, &info, false) {
                            if self.rec(act).task != Some(tt) {
                                self.destroy_if_possible(act);
                            }
                        }
                    }
                }
            }
            let code = self.recycle_task(&mut s, tt, top, reused_task);
            if code != START_SUCCESS {
                return Ok(code);
            }
        } else {
            s.adding_to_task = true;
        }

        // If the activity being launched is the same as the one currently at the top, then we
        // need to check if it should only be launched once.
        if let Some(f) = self.focused_task() {
            let code = self.deliver_to_current_top_if_needed(&mut s, f);
            if code != START_SUCCESS {
                return Ok(code);
            }
        }

        let started_task: TaskId;
        if new_task {
            // `Task.startActivityLocked`: "If a new task is being launched, then mark the existing top activity as supporting
            // picture-in-picture while pausing only if the starting activity would not be considered an overlay"
            if s.do_resume && !s.avoid_move {
                let disallow = s.options.disallow_enter_pip_while_launching;
                self.enable_enter_pip_on_task_switch(prev_top_task, disallow);
            }
            let t = self.set_new_task(&mut s);
            started_task = t;
        } else {
            started_task = target_task.unwrap();
            if s.adding_to_task {
                self.add_or_reparent_starting_activity(&s, started_task, false);
            }
        }
        if s.do_resume && !s.avoid_move {
            self.move_task_to_front_internal(started_task, "reuseOrNewTask");
        }
        self.recents_add(started_task);
        // "If Activity's launching into PiP, move the mStartActivity immediately to pinned mode."
        if let Some(p) = s.options.launch_into_pip.clone() {
            self.launch_into_pip(r, s.source, p);
        }
        Ok(START_SUCCESS)
    }

    /// `ActivityStarter.computeLaunchingTaskFlags`.
    fn compute_launching_task_flags(&mut self, s: &mut Start) -> Result<(), TaskError> {
        let r = s.r;
        let single = matches!(s.launch_mode, LaunchMode::SingleInstance | LaunchMode::SingleTask);
        let attached_in_task = s.in_task.filter(|t| self.tasks.get(t).map(|x| x.attached).unwrap_or(false));
        if s.source.is_none() && attached_in_task.is_some() {
            let it = attached_in_task.unwrap();
            let base = self.task(it).base_intent().cloned();
            let Some(base) = base else {
                return Err(TaskError::IllegalArgument(format!("Launching into task without base intent: {it}")));
            };
            let root = self.root_activity(it);
            if single {
                if base.component != self.rec(r).intent.component {
                    return Err(TaskError::IllegalArgument(format!(
                        "Trying to launch singleInstance/Task {r:?} into different task {it}"
                    )));
                }
                if root.is_some() {
                    return Err(TaskError::IllegalArgument(format!(
                        "Caller with mInTask {it} has root but target is singleInstance/Task"
                    )));
                }
            }
            if root.is_none() {
                let foi = flags::NEW_TASK | flags::MULTIPLE_TASK | flags::NEW_DOCUMENT | flags::RETAIN_IN_RECENTS;
                s.launch_flags = (s.launch_flags & !foi) | (base.flags & foi);
                self.rec_mut(r).intent.flags = s.launch_flags;
                self.set_task_intent(it, r);
                s.adding_to_task = true;
            } else if s.launch_flags & flags::NEW_TASK != 0 {
                s.adding_to_task = false;
            } else {
                s.adding_to_task = true;
            }
        } else {
            s.in_task = None;
        }
        if s.in_task.is_none() {
            match s.source {
                None => {
                    if s.launch_flags & flags::NEW_TASK == 0 {
                        s.launch_flags |= flags::NEW_TASK;
                    }
                }
                Some(src) => {
                    if self.rec(src).info.launch_mode == LaunchMode::SingleInstance || single {
                        s.launch_flags |= flags::NEW_TASK;
                    }
                }
            }
        }
        s.launch_flags &= !flags::LAUNCH_ADJACENT;
        Ok(())
    }

    /// `ActivityStarter.resolveReusableTask`.
    fn resolve_reusable_task(&self, s: &Start) -> Option<TaskId> {
        if let Some(id) = s.options.launch_task_id {
            return self.any_task(id);
        }
        let single = matches!(s.launch_mode, LaunchMode::SingleInstance | LaunchMode::SingleTask);
        let mut put = (s.launch_flags & flags::NEW_TASK != 0 && s.launch_flags & flags::MULTIPLE_TASK == 0) || single;
        put &= s.in_task.is_none() && self.rec(s.r).result_to.is_none();
        let mut intent_activity = None;
        if put {
            if s.launch_mode == LaunchMode::SingleInstance {
                let (intent, info) = (self.rec(s.r).intent.clone(), self.rec(s.r).info.clone());
                intent_activity = self.find_activity(&intent, &info, false);
            } else {
                intent_activity = self.find_task_for(s.r);
            }
        }
        if let Some(ia) = intent_activity {
            if s.launch_mode == LaunchMode::SingleInstancePerTask {
                let t = self.rec(ia).task.unwrap();
                let root = self.root_activity(t);
                if root.map(|x| self.rec(x).component != self.rec(s.r).component).unwrap_or(true) {
                    intent_activity = None;
                }
            }
        }
        intent_activity.and_then(|a| self.rec(a).task)
    }

    /// `RootWindowContainer.findActivity`.
    pub(crate) fn find_activity(&self, intent: &Intent, info: &ActivityInfo, compare_filters: bool) -> Option<ActivityToken> {
        let cls = match &info.target_activity {
            Some(t) => ComponentName::new(info.package_name(), t),
            None => intent.component.clone()?,
        };
        let user = info.uid / PER_USER_RANGE;
        for tid in self.tasks_top_down() {
            for a in self.task(tid).activities.iter().rev().copied() {
                let r = self.rec(a);
                if r.finishing || r.user_id != user {
                    continue;
                }
                if compare_filters {
                    if r.intent.filter_equals(intent) {
                        return Some(a);
                    }
                } else if r.component == cls {
                    return Some(a);
                }
            }
        }
        None
    }

    /// `RootWindowContainer.FindTaskResult`: the top activity of the best matching task.
    fn find_task_for(&self, r: ActivityToken) -> Option<ActivityToken> {
        let rr = self.rec(r);
        let cls = match &rr.info.target_activity {
            Some(t) => ComponentName::new(rr.info.package_name(), t),
            None => rr.intent.component.clone().unwrap(),
        };
        let user = rr.info.uid / PER_USER_RANGE;
        let is_document = rr.intent.is_document();
        let document_data = if is_document { rr.intent.data.clone() } else { None };
        let aff = rr.task_affinity.clone();
        let mut ideal = None;
        let mut candidate = None;
        for tid in self.tasks_top_down() {
            let t = self.task(tid);
            if t.user_id != user {
                continue;
            }
            let Some(top) = self.top_non_finishing(tid) else { continue };
            let tr = self.rec(top);
            if tr.finishing || tr.user_id != user || tr.info.launch_mode == LaunchMode::SingleInstance {
                continue;
            }
            let (task_is_document, task_doc_data) = match (&t.intent, &t.affinity_intent) {
                (Some(i), _) if i.is_document() => (true, i.data.clone()),
                (_, Some(i)) if i.is_document() => (true, i.data.clone()),
                _ => (false, None),
            };
            if t.real_activity.as_ref() == Some(&cls) && document_data == task_doc_data {
                ideal = Some(top);
                break;
            } else if t
                .affinity_intent
                .as_ref()
                .and_then(|i| i.component.as_ref())
                .map(|c| *c == cls)
                .unwrap_or(false)
                && document_data == task_doc_data
            {
                ideal = Some(top);
                break;
            } else if !is_document
                && !task_is_document
                && ideal.is_none()
                && candidate.is_none()
                && t.root_affinity.is_some()
                && t.root_affinity.as_deref() == Some(aff.as_str())
            {
                candidate = Some(top);
            }
        }
        ideal.or(candidate)
    }

    /// `ActivityStarter.computeTargetTask`.
    fn compute_target_task(&mut self, s: &mut Start) -> Option<TaskId> {
        if self.rec(s.r).result_to.is_none() && s.in_task.is_none() && !s.adding_to_task && s.launch_flags & flags::NEW_TASK != 0 {
            return None;
        }
        if let Some(src) = s.source {
            return self.rec(src).task;
        }
        if let Some(it) = s.in_task {
            return Some(it);
        }
        // The top task of the display.
        self.z_order.last().copied().and_then(|t| self.top_non_finishing(t).map(|_| t))
    }

    /// `ActivityStarter.recycleTask`.
    fn recycle_task(&mut self, s: &mut Start, target_task: TaskId, target_top: ActivityToken, reused: Option<TaskId>) -> i32 {
        use start::*;
        if self.task(target_task).user_id != self.rec(s.r).user_id {
            s.adding_to_task = true;
            return START_SUCCESS;
        }
        if reused.is_some() && self.task(target_task).intent.is_none() {
            // The task was created by a reparent and now gets its base intent.
            self.set_task_intent(target_task, s.r);
        }
        // setTargetRootTaskIfNeeded
        let (intent_task, intent_activity) = (target_task, target_top);
        self.task_mut(intent_task).last_active_time = self.now;
        let focused_top = self
            .focused_task()
            .and_then(|f| self.top_running_non_delayed(f, s.not_top))
            .and_then(|a| self.rec(a).task);
        let different_top_task = focused_top != Some(intent_task);
        if different_top_task && !s.avoid_move {
            self.rec_mut(s.r).intent.flags |= flags::BROUGHT_TO_FRONT;
            let was_top_of_visible = self.task(intent_task).visible && self.top_running(intent_task) == Some(intent_activity);
            self.move_task_to_front_internal(intent_task, "bringingFoundTaskToFront");
            s.moved_to_front = !was_top_of_visible;
        }
        if s.start_flags & START_FLAG_ONLY_IF_NEEDED != 0 {
            if !s.moved_to_front && s.do_resume && !s.avoid_move {
                self.move_task_to_front_internal(intent_task, "intentActivityFound");
            }
            return START_RETURN_INTENT_TO_CALLER;
        }
        let reused_top = reused.and_then(|t| self.top_non_finishing(t));
        self.comply_activity_flags(s, target_task, reused_top);
        if s.adding_to_task {
            return START_SUCCESS;
        }
        let mut tt_top = s.moved_to_top_activity.unwrap_or(target_top);
        if self.records.get(&tt_top).map(|r| r.finishing).unwrap_or(true) {
            tt_top = match self.top_non_finishing(target_task) {
                Some(t) => t,
                None => return START_SUCCESS,
            };
        }
        let _ = tt_top;
        if !s.moved_to_front && s.do_resume && !s.avoid_move {
            self.move_task_to_front_internal(target_task, "intentActivityFound");
        }
        if s.moved_to_front { START_TASK_TO_FRONT } else { START_DELIVERED_TO_TOP }
    }

    /// `ActivityStarter.complyActivityFlags`.
    fn comply_activity_flags(&mut self, s: &mut Start, target_task: TaskId, reused_activity: Option<ActivityToken>) {
        let r = s.r;
        let mut target_top = self.top_non_finishing(target_task);
        let reset_task = reused_activity.is_some() && s.launch_flags & flags::RESET_TASK_IF_NEEDED != 0;
        if reset_task {
            if let Some(tt) = target_top {
                target_top = Some(self.reset_task_if_needed(tt, r));
            }
        }
        let comp = self.rec(r).component.clone();
        let user = self.rec(r).user_id;
        let single3 = matches!(
            s.launch_mode,
            LaunchMode::SingleInstance | LaunchMode::SingleTask | LaunchMode::SingleInstancePerTask
        );
        if s.launch_flags & (flags::NEW_TASK | flags::CLEAR_TASK) == (flags::NEW_TASK | flags::CLEAR_TASK) {
            self.perform_clear_task_for_reuse(target_task);
            self.set_task_intent(target_task, r);
            s.adding_to_task = true;
        } else if s.launch_flags & flags::CLEAR_TOP != 0 || is_document_launches_into_existing(s.launch_flags) || single3 {
            let (clear_top, finish_count) = self.perform_clear_top(target_task, r, s.launch_flags);
            match clear_top {
                Some(ct) if self.records.contains_key(&ct) && !self.rec(ct).finishing => {
                    if finish_count > 0 {
                        s.moved_to_top_activity = Some(ct);
                    }
                    if self.is_root_of_task(ct) {
                        self.set_task_intent(target_task, r);
                    }
                    self.deliver_new_intent_once(s, ct);
                }
                _ => {
                    s.adding_to_task = true;
                }
            }
        } else if s.launch_flags & flags::CLEAR_TOP == 0 && !s.adding_to_task && s.launch_flags & flags::REORDER_TO_FRONT != 0 {
            let act = self.find_activity_in_history(target_task, &comp, user);
            match act {
                Some(a) => {
                    let moved = self.move_activity_to_front(a);
                    if moved {
                        s.moved_to_top_activity = Some(a);
                    }
                    self.deliver_new_intent_once(s, a);
                }
                None => s.adding_to_task = true,
            }
        } else if self.task(target_task).real_activity.as_ref() == Some(&comp) {
            if Some(target_task) == s.in_task {
                // Bringing up an existing activity from a recent task: nothing to add.
            } else if (s.launch_flags & flags::SINGLE_TOP != 0 || s.launch_mode == LaunchMode::SingleTop)
                && target_top.map(|t| self.rec(t).component == comp).unwrap_or(false)
                && self.rec(r).result_to.is_none()
            {
                let tt = target_top.unwrap();
                if self.is_root_of_task(tt) {
                    self.set_task_intent(target_task, r);
                }
                self.deliver_new_intent_once(s, tt);
            } else if !self.task_is_same_intent_filter(target_task, r) {
                s.adding_to_task = true;
            } else if reused_activity.is_none() {
                s.adding_to_task = true;
            }
        } else if !reset_task {
            s.adding_to_task = true;
        } else if !self.task(target_task).root_was_reset {
            self.set_task_intent(target_task, r);
        }
    }

    /// `ActivityStarter.deliverNewIntent` (once per start).
    fn deliver_new_intent_once(&mut self, s: &mut Start, a: ActivityToken) {
        if s.intent_delivered {
            return;
        }
        let intent = self.rec(s.r).intent.clone();
        let referrer = self.rec(s.r).launched_from_package.clone();
        self.deliver_new_intent(a, intent, &referrer);
        s.intent_delivered = true;
    }

    /// `ActivityStarter.deliverToCurrentTopIfNeeded`.
    fn deliver_to_current_top_if_needed(&mut self, s: &mut Start, top_task: TaskId) -> i32 {
        use start::*;
        let Some(top) = self.top_running_non_delayed(top_task, s.not_top) else { return START_SUCCESS };
        let tr = self.rec(top);
        let sr = self.rec(s.r);
        let dont_start = tr.component == sr.component
            && tr.user_id == sr.user_id
            && self.attached(top)
            && (s.launch_flags & flags::SINGLE_TOP != 0 || s.launch_mode == LaunchMode::SingleTop);
        if !dont_start {
            return START_SUCCESS;
        }
        if s.start_flags & START_FLAG_ONLY_IF_NEEDED != 0 {
            return START_RETURN_INTENT_TO_CALLER;
        }
        if let Some(to) = self.rec(s.r).result_to {
            let (who, code) = (self.rec(s.r).result_who.clone(), self.rec(s.r).request_code);
            self.send_result(to, who, code, RESULT_CANCELED, None, INVALID_UID);
            self.rec_mut(s.r).result_to = None;
        }
        self.deliver_new_intent_once(s, top);
        START_DELIVERED_TO_TOP
    }

    /// `ActivityStarter.setNewTask`: create a task for the starting activity.
    fn set_new_task(&mut self, s: &mut Start) -> TaskId {
        let r = s.r;
        let id = self.next_task_id;
        self.next_task_id += 1;
        let cfg = self.cfg.default_configuration.clone();
        let now = self.now;
        self.tasks.insert(id, Task::new(id, cfg, now));
        self.set_task_intent_raw(id, self.rec(r).intent.clone(), self.rec(r).info.clone());
        let (uid, pkg) = (self.rec(r).launched_from_uid, self.rec(r).launched_from_package.clone());
        {
            let t = self.task_mut(id);
            t.calling_uid = uid;
            t.calling_package = pkg;
        }
        let (real, aff, rz, user) = {
            let t = self.task(id);
            (t.real_activity.clone(), t.affinity.clone(), t.resize_mode != resize_mode::UNRESIZEABLE, t.user_id)
        };
        self.attach_task(id, s.do_resume);
        self.push(crate::effects::Effect::TaskCreated { task: id, real_activity: real, affinity: aff, resizeable: rz, user_id: user });
        self.add_or_reparent_starting_activity(s, id, true);
        id
    }

    /// `ActivityStarter.addOrReparentStartingActivity`.
    fn add_or_reparent_starting_activity(&mut self, s: &Start, task: TaskId, new_task: bool) {
        let r = s.r;
        if !self.task(task).attached {
            // A task restored from recents re-enters the hierarchy.
            self.attach_task(task, s.do_resume);
            let (real, aff, rz, user) = {
                let t = self.task(task);
                (t.real_activity.clone(), t.affinity.clone(), t.resize_mode != resize_mode::UNRESIZEABLE, t.user_id)
            };
            self.push(crate::effects::Effect::TaskCreated { task, real_activity: real, affinity: aff, resizeable: rz, user_id: user });
        }
        let comp = self.rec(r).component.clone();
        self.rec_mut(r).task = Some(task);
        self.rec_mut(r).is_forward = true;
        self.task_mut(task).activities.push(r);
        self.task_mut(task).last_active_time = self.now;
        self.mutations += 1;
        self.push(crate::effects::Effect::ActivityAdded { token: r, task, component: comp });
        // `ActivityRecord.showStartingWindow` -> `getStartingWindowType`: a splash screen for an activity that opens a task or whose process
        // is not running (nothing of it is on screen yet); not for one in a running process that joins a task already on screen (the
        // window below stays until the new one has drawn) and not for a translucent one (the activity below shows through it anyway).
        let process_running = self.proc_attached(&self.proc_key(r)).is_some();
        if (new_task || !process_running) && !self.rec(r).info.translucent {
            self.push(crate::effects::Effect::StartingWindow { token: r, task, new_task, process_running });
        }
        self.push(crate::effects::Effect::TaskChanged { task });
    }

    /// `ActivityTaskManagerService.startActivityFromRecents(taskId)`.
    pub fn start_activity_from_recents(&mut self, task_id: TaskId) -> Result<i32, TaskError> {
        let Some(tid) = self.any_task(task_id) else {
            return Err(TaskError::IllegalArgument(format!("Task {task_id} not found.")));
        };
        if self.root_activity(tid).is_some() && self.task(tid).attached {
            self.user_leaving = true;
            self.move_task_to_front_internal(tid, "startActivityFromRecents");
            self.settle();
            return Ok(start::START_TASK_TO_FRONT);
        }
        // No activities left: start the task's base intent again inside the same task.
        let t = self.task(tid);
        let (Some(intent), Some(info)) = (t.base_intent().cloned(), t.info.clone()) else {
            return Err(TaskError::IllegalArgument(format!("Task {task_id} has no base intent.")));
        };
        let caller = Caller::new(-1, t.calling_uid, &t.calling_package);
        let mut intent = intent;
        intent.flags |= flags::LAUNCHED_FROM_HISTORY;
        let mut req = StartRequest::new(caller, intent, info);
        req.launch_source = LaunchSource::Home;
        req.options.launch_task_id = Some(tid);
        let res = self.start_activity_impl(req);
        self.settle();
        res
    }
}
