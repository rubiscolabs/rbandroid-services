//! Picture-in-picture in the task manager: entering (`enterPictureInPictureMode`, auto-enter while pausing, launch into PiP),
//! the pinned task, the params, expanding and closing.
//!
//! Android references (services/core/java/com/android/server/wm): `ActivityClientController.enterPictureInPictureMode /
//! setPictureInPictureParams / ensureValidPictureInPictureActivityParams / requestPictureInPictureMode`,
//! `ActivityTaskManagerService.enterPictureInPictureMode`, `ActivityRecord.checkEnterPictureInPictureState /
//! supportsPictureInPicture / setPictureInPictureParams`, `RootWindowContainer.moveActivityToPinnedRootTask(Inner)`,
//! `Task.setWindowingMode` (leaving PINNED), `Task.dismissPip`, `Task.enableEnterPipOnTaskSwitch /
//! findEnterPipOnTaskSwitchCandidate`, `TaskFragment.startPausing` (auto-enter), `WindowConfiguration.canReceiveKeys`.
//!
//! The model: a pinned task is a task whose configuration has `windowing_mode == WINDOWING_MODE_PINNED` and whose
//! `Task::pip` is set. At most one exists. It is always on top of the z-order, always visible (unless the shell hides it),
//! never focused (`focused_task` skips it), and its top activity is `PAUSED` instead of `RESUMED` (`ActivityRecord.isFocusable`
//! is false, so `shouldPauseActivity`): visible, started, not stopped. The app learns about the mode through the
//! configuration (`windowConfiguration.windowingMode`), from which `ActivityThread.handleWindowingModeChangeIfNeeded` calls
//! `onPictureInPictureModeChanged` / `onMultiWindowModeChanged`.

use crate::effects::*;
use crate::manager::*;
use crate::model::*;
use crate::pip::*;
use crate::types::*;

/// How long after a launch with `disallowEnterPictureInPictureWhileLaunching` the covered activity still may not auto-enter.
const PIP_DISALLOW_WINDOW_MS: u64 = 3_000;

impl TaskManager {
    // =====================================================================================
    // queries
    // =====================================================================================

    /// The pinned task of the display, if any (`TaskDisplayArea.getRootPinnedTask`).
    pub fn pinned_task(&self) -> Option<TaskId> {
        self.z_order.iter().rev().copied().find(|t| self.task(*t).pip.is_some())
    }

    /// Whether the task is the picture-in-picture task.
    pub fn task_in_pip(&self, task: TaskId) -> bool {
        self.tasks.get(&task).is_some_and(|t| t.pip.is_some())
    }

    /// `ActivityRecord.inPinnedWindowingMode`.
    pub fn activity_in_pip(&self, a: ActivityToken) -> bool {
        self.records.get(&a).and_then(|r| r.task).is_some_and(|t| self.task_in_pip(t))
    }

    /// `WindowConfiguration.windowingMode` of the task's configuration.
    pub fn task_windowing_mode(&self, task: TaskId) -> Option<i32> {
        self.tasks.get(&task).map(|t| t.config.windowing_mode)
    }

    /// `Task.getPictureInPictureParams`: the params of the task's top activity, `None` when none were ever set.
    pub fn task_pip_params(&self, task: TaskId) -> Option<PictureInPictureParams> {
        let a = self.top_non_finishing(*self.tasks.get(&task).map(|_| &task)?)?;
        let p = &self.rec(a).pip_args;
        if p.empty() { None } else { Some(p.clone()) }
    }

    /// `ActivityRecord.pictureInPictureArgs`.
    pub fn activity_pip_params(&self, a: ActivityToken) -> Option<PictureInPictureParams> {
        self.records.get(&a).map(|r| r.pip_args.clone())
    }

    /// `TaskInfo.lastParentTaskIdBeforePip`.
    pub fn pip_last_parent(&self, task: TaskId) -> Option<TaskId> {
        self.tasks.get(&task).and_then(|t| t.pip.as_ref()).and_then(|p| p.last_parent)
    }

    /// `PictureInPictureUiState.isStashed` of the pinned task.
    pub fn pip_stashed(&self, task: TaskId) -> bool {
        self.tasks.get(&task).and_then(|t| t.pip.as_ref()).is_some_and(|p| p.stashed)
    }

    /// The configuration of a task (bounds in display space, windowing mode, dp sizes).
    pub fn task_configuration(&self, task: TaskId) -> Option<Configuration> {
        self.tasks.get(&task).map(|t| t.config.clone())
    }

    pub fn pip_config(&self) -> &PipConfig {
        &self.cfg.pip
    }

    /// Stable insets of the display (`[left, top, right, bottom]`, pixels) the PiP window keeps clear of.
    pub fn set_pip_display_insets(&mut self, insets: [i32; 4]) {
        self.pip_insets = insets;
    }

    /// Lock task mode (`getLockTaskModeState() != LOCK_TASK_MODE_NONE`): an app that is locked cannot enter PiP.
    pub fn set_lock_task_mode(&mut self, active: bool) {
        self.lock_task_active = active;
    }

    fn pip_display(&self) -> PipDisplay {
        let c = &self.cfg.default_configuration;
        PipDisplay { bounds: c.bounds, insets: self.pip_insets, density_dpi: c.density_dpi }
    }

    // =====================================================================================
    // the rules
    // =====================================================================================

    /// `ActivityRecord.supportsPictureInPicture`: the device supports it and the manifest says so.
    pub(crate) fn supports_pip(&self, a: ActivityToken) -> bool {
        self.cfg.pip.supported && info_supports_pip(&self.rec(a).info)
    }

    /// `ActivityRecord.checkEnterPictureInPictureState(caller, beforeStopping)`.
    pub(crate) fn check_enter_pip_state(&self, a: ActivityToken, before_stopping: bool) -> bool {
        let r = self.rec(a);
        if !self.supports_pip(a) {
            return false;
        }
        // `OP_PICTURE_IN_PICTURE` allowed for the package
        if !self.policy.check_pip_app_op(r.info.uid, r.info.package_name()) {
            return false;
        }
        // "top activity of its task fragment": this prevents trampolines followed by `enterPictureInPictureMode()` from below
        let Some(tid) = r.task else { return false };
        if self.top_non_finishing(tid) != Some(a) {
            return false;
        }
        if r.launch_into_pip {
            return true;
        }
        let locked = self.lock_task_active;
        let has_root_pinned = self.pinned_task().is_some();
        // We don't allow auto-PiP when something else is already pipped.
        if before_stopping && has_root_pinned {
            return false;
        }
        match r.state {
            ActivityState::Resumed => !locked && (r.enter_pip_on_task_switch || !before_stopping),
            ActivityState::Pausing | ActivityState::Paused => !locked && !has_root_pinned && r.enter_pip_on_task_switch,
            ActivityState::Stopping => r.enter_pip_on_task_switch && !locked && !has_root_pinned,
            _ => false,
        }
    }

    /// `Task.findEnterPipOnTaskSwitchCandidate` + `enableEnterPipOnTaskSwitch`: a task switch is under way, the top
    /// activity of `top_task` may enter PiP while it pauses.
    pub(crate) fn enable_enter_pip_on_task_switch(&mut self, top_task: Option<TaskId>, disallow: bool) {
        let Some(t) = top_task else { return };
        if !self.tasks.contains_key(&t) || self.task_in_pip(t) {
            return;
        }
        let Some(a) = self.top_non_finishing(t) else { return };
        if disallow {
            // `ActivityOptions.disallowEnterPictureInPictureWhileLaunching`: this launch must not trigger auto-enter
            let until = self.now + PIP_DISALLOW_WINDOW_MS;
            self.rec_mut(a).pip_disallowed_until = until;
            return;
        }
        if self.now < self.rec(a).pip_disallowed_until {
            return;
        }
        if matches!(self.rec(a).state, ActivityState::Resumed | ActivityState::Pausing) && self.supports_pip(a) {
            self.rec_mut(a).enter_pip_on_task_switch = true;
        }
    }

    // =====================================================================================
    // IActivityClientController
    // =====================================================================================

    /// `ActivityClientController.ensureValidPictureInPictureActivityParams`: the checks both PiP calls make. Truncates the
    /// actions. Returns the exception the call throws.
    fn ensure_valid_pip_params(&mut self, caller: &str, token: ActivityToken, params: &mut PictureInPictureParams) -> Result<(), TaskError> {
        if !self.cfg.pip.supported {
            return Err(TaskError::IllegalState(format!("{caller}: Device doesn't support picture-in-picture mode.")));
        }
        let Some(r) = self.records.get(&token) else {
            return Err(TaskError::IllegalState(format!("{caller}: Can't find activity for token={token:?}")));
        };
        if !self.supports_pip(token) {
            return Err(TaskError::IllegalState(format!("{caller}: Current activity does not support picture-in-picture.")));
        }
        // Rate limit how frequent an app can request an aspect ratio change (`CountQuotaTracker`).
        let pkg = r.info.package_name().to_string();
        let changes = r.pip_args.has_set_aspect_ratio() && params.has_set_aspect_ratio() && r.pip_args.aspect_ratio != params.aspect_ratio;
        if changes {
            let now = self.now;
            let (limit, window) = (self.cfg.pip.aspect_ratio_quota, self.cfg.pip.aspect_ratio_quota_window_ms);
            let ev = self.pip_quota.entry(pkg.clone()).or_default();
            ev.retain(|t| now.saturating_sub(*t) < window);
            if ev.len() >= limit {
                return Err(TaskError::IllegalState(format!("{caller}: Too many PiP aspect ratio change requests from {pkg}")));
            }
            ev.push(now);
        }
        let (min, max) = (self.cfg.pip.min_aspect_ratio, self.cfg.pip.max_aspect_ratio);
        if params.has_set_aspect_ratio() && !self.cfg.pip.is_valid_aspect_ratio(params.aspect_ratio_float()) {
            return Err(TaskError::IllegalArgument(format!("{caller}: Aspect ratio is too extreme (must be between {min:.6} and {max:.6}).")));
        }
        if self.cfg.pip.expanded_supported
            && params.has_set_expanded_aspect_ratio()
            && !self.cfg.pip.is_valid_expanded_aspect_ratio(params.expanded_aspect_ratio_float())
        {
            return Err(TaskError::IllegalArgument(format!(
                "{caller}: Expanded aspect ratio is not extreme enough (must not be between {min:.6} and {max:.6})."
            )));
        }
        params.truncate_actions(self.cfg.pip.max_actions);
        Ok(())
    }

    /// `IActivityClientController.enterPictureInPictureMode(token, params)`: `Ok(true)` when the activity is now (or already
    /// was) in picture-in-picture, `Ok(false)` when it cannot enter now; the exceptions are the `Err`s.
    pub fn enter_picture_in_picture_mode(&mut self, token: ActivityToken, mut params: PictureInPictureParams) -> Result<bool, TaskError> {
        self.ensure_valid_pip_params("enterPictureInPictureMode", token, &mut params)?;
        let r = self.enter_pip(token, &params, true, false);
        self.settle();
        Ok(r)
    }

    /// `IActivityClientController.setPictureInPictureParams(token, params)`.
    pub fn set_picture_in_picture_params(&mut self, token: ActivityToken, mut params: PictureInPictureParams) -> Result<(), TaskError> {
        self.ensure_valid_pip_params("setPictureInPictureParams", token, &mut params)?;
        self.apply_pip_params(token, &params);
        self.settle();
        Ok(())
    }

    /// `IActivityClientController.setShouldDockBigOverlays`.
    pub fn set_should_dock_big_overlays(&mut self, token: ActivityToken, should_dock: bool) {
        let Some(r) = self.records.get_mut(&token) else { return };
        r.should_dock_big_overlays = should_dock;
        if let Some(t) = r.task {
            self.push(Effect::TaskChanged { task: t });
            if self.task_in_pip(t) {
                self.push(Effect::PipParamsChanged { task: t });
            }
        }
    }

    /// `ActivityRecord.shouldDockBigOverlays`.
    pub fn activity_should_dock_big_overlays(&self, token: ActivityToken) -> bool {
        self.records.get(&token).is_some_and(|r| r.should_dock_big_overlays)
    }

    /// `ActivityRecord.setPictureInPictureParams`: merge, adjust the source hint, tell the shell.
    fn apply_pip_params(&mut self, a: ActivityToken, p: &PictureInPictureParams) {
        let Some(tid) = self.rec(a).task else { return };
        let (ox, oy) = {
            let b = self.task(tid).config.bounds;
            (b[0], b[1])
        };
        let old_ratio = self.rec(a).pip_args.aspect_ratio;
        let old_title = (self.rec(a).pip_args.title.clone(), self.rec(a).pip_args.subtitle.clone());
        self.rec_mut(a).pip_args.copy_only_set(p);
        // `adjustPictureInPictureParamsIfNeeded`: the hint is relative to the root view; make it display relative
        if p.has_source_bounds_hint() {
            if let Some(h) = &mut self.rec_mut(a).pip_args.source_rect_hint {
                *h = [h[0] + ox, h[1] + oy, h[2] + ox, h[3] + oy];
            }
        }
        self.mutations += 1;
        if self.task_in_pip(tid) {
            // the window follows the new aspect ratio (WM Shell: `PipTaskOrganizer.onTaskInfoChanged` -> resize)
            let new_ratio = self.rec(a).pip_args.aspect_ratio;
            if new_ratio != old_ratio {
                if let Some(r) = new_ratio.map(|r| r.float_value()).filter(|r| r.is_finite() && *r > 0.0) {
                    self.resize_pip_for_aspect(tid, r);
                }
            }
            let _ = old_title;
            self.push(Effect::PipParamsChanged { task: tid });
            self.push(Effect::TaskChanged { task: tid });
        }
    }

    /// `ActivityClientController.requestPictureInPictureMode`: the system (a shell gesture or button) asks `a` to enter PiP.
    /// `false` when it is pinned or cannot enter; with auto-enter on it enters at once, else the activity is asked
    /// (`EnterPipRequestedItem` -> `onPictureInPictureRequested`).
    pub fn request_picture_in_picture_mode(&mut self, token: ActivityToken) -> bool {
        if !self.in_history(token) || self.activity_in_pip(token) {
            return false;
        }
        if !self.check_enter_pip_state(token, false) {
            return false;
        }
        let params = self.rec(token).pip_args.clone();
        let ok = if params.is_auto_enter_enabled() {
            self.enter_pip(token, &params, false, false)
        } else if let Some(app) = self.app_of(token) {
            self.push(Effect::EnterPipRequested { app, token });
            true
        } else {
            false
        };
        self.settle();
        ok
    }

    /// `ActivityTaskManagerService.onPictureInPictureUiStateChanged(pipState)` (SystemUI -> activity): the state goes to the
    /// pinned task's top activity, or the top standard task's when nothing is pinned.
    pub fn on_pip_ui_state_changed(&mut self, stashed: bool, transitioning_to_pip: bool) {
        let task = self.pinned_task().or_else(|| self.z_order.last().copied());
        let Some(t) = task else { return };
        if let Some(p) = self.tasks.get_mut(&t).and_then(|t| t.pip.as_mut()) {
            p.stashed = stashed;
        }
        let Some(a) = self.top_non_finishing(t) else { return };
        if matches!(self.rec(a).state, ActivityState::Destroying | ActivityState::Destroyed) {
            return;
        }
        if let Some(app) = self.app_of(a) {
            self.push(Effect::PipUiState { app, token: a, stashed, transitioning_to_pip });
        }
        self.settle();
    }

    // =====================================================================================
    // entering
    // =====================================================================================

    /// `ActivityTaskManagerService.enterPictureInPictureMode(r, params, fromClient, isAutoEnter)`.
    pub(crate) fn enter_pip(&mut self, a: ActivityToken, params: &PictureInPictureParams, from_client: bool, is_auto_enter: bool) -> bool {
        // already in picture-in-picture mode: just return
        if self.activity_in_pip(a) {
            return true;
        }
        if !self.check_enter_pip_state(a, false) {
            return false;
        }
        // "If the app is using auto-enter, and it explicitly requests entering PiP while pausing, return false immediately
        // since auto-enter should take in place instead."
        if from_client && self.rec(a).state == ActivityState::Pausing && params.is_auto_enter_enabled() {
            return false;
        }
        self.rec_mut(a).auto_entering_pip = is_auto_enter;
        self.apply_pip_params(a, params);
        self.move_activity_to_pinned_task(a, None);
        self.rec_mut(a).auto_entering_pip = false;
        // "Continue the pausing process after entering pip."
        if self.rec(a).state == ActivityState::Pausing && self.rec(a).pause_pending_for_pip {
            self.rec_mut(a).pause_pending_for_pip = false;
            if let Some(app) = self.app_of(a) {
                let finishing = self.rec(a).finishing;
                self.push(Effect::Pause { app, token: a, finishing, user_leaving: false, pause_immediately: false, auto_entering_pip: true });
            }
        }
        true
    }

    /// `RootWindowContainer.moveActivityToPinnedRootTask(r, launchIntoPipHostActivity, ...)`.
    ///
    /// A task with only this activity is pinned as it is; otherwise the activity moves to a new task (`autoRemoveRecents`)
    /// that remembers the old one (`mLastParentBeforePip`) so that expanding puts the activity back.
    pub(crate) fn move_activity_to_pinned_task(&mut self, r: ActivityToken, launch_host: Option<TaskId>) {
        let Some(src) = self.rec(r).task else { return };
        if self.task_in_pip(src) {
            return; // already pinned
        }
        // Only one PiP: "The new ActivityRecord should replace the existing PiP, so it's more desirable that the old PiP
        // disappears instead of turning to full-screen" (`removeRootTasksInWindowingModes(WINDOWING_MODE_PINNED)`).
        if let Some(old) = self.pinned_task() {
            if old != src {
                // it stops being the pinned window at once (as `Task.setWindowingMode` would), its activities finish
                self.pinned_task_gone(old);
                self.remove_task_internal(old, true, "pip-replaced");
            }
        }
        let live = self.task(src).activities.iter().filter(|x| !self.rec(**x).finishing).count();
        let single = live <= 1 && launch_host.is_none();
        // entry bounds from the params (`PipBoundsAlgorithm.getEntryDestinationBounds`)
        let restore = self.task(src).config.clone();
        let ratio = self.rec(r).pip_args.aspect_ratio_float();
        let screen = entry_bounds(&self.cfg.pip, self.pip_display(), ratio);
        let bounds = place(&self.cfg.pip, screen);
        let density = restore.density_dpi.max(1);
        let mut pinned_cfg = restore.clone();
        pinned_cfg.windowing_mode = WINDOWING_MODE_PINNED;
        pinned_cfg.bounds = bounds;
        pinned_cfg.screen_width_dp = ((bounds[2] - bounds[0]).max(1) as i64 * 160 / density as i64) as i32;
        pinned_cfg.screen_height_dp = ((bounds[3] - bounds[1]).max(1) as i64 * 160 / density as i64) as i32;
        let (pkg, user) = (self.rec(r).info.package_name().to_string(), self.rec(r).user_id);
        let pinned = if single {
            let t = self.task_mut(src);
            t.visible = true;
            t.pip = Some(PipTask { last_parent: None, restore, stashed: false });
            t.config = pinned_cfg;
            src
        } else {
            // with company the activity moves to a NEW task, which is announced as the pinned one *before* the activity arrives in it, so
            // the window manager lays the activity's windows out once, against the PiP bounds
            let id = self.next_task_id;
            self.next_task_id += 1;
            let now = self.now;
            let mut t = Task::new(id, pinned_cfg, now);
            {
                let rr = self.rec(r);
                t.affinity = Some(rr.info.task_affinity.clone());
                t.root_affinity = t.affinity.clone();
                t.user_id = rr.user_id;
                t.effective_uid = rr.info.uid;
                t.resize_mode = rr.info.resize_mode;
                t.calling_uid = rr.launched_from_uid;
                t.calling_package = rr.launched_from_package.clone();
                t.info = Some(rr.info.clone());
            }
            t.has_been_visible = true;
            // `rootTask.autoRemoveRecents = true`: expanding returns the activity to its old task and the empty one goes
            t.auto_remove_recents = true;
            t.pip = Some(PipTask { last_parent: Some(launch_host.unwrap_or(src)), restore, stashed: false });
            self.tasks.insert(id, t);
            let (intent, info) = (self.rec(r).intent.clone(), self.rec(r).info.clone());
            self.set_task_intent_raw(id, intent, info);
            self.attach_task(id, true);
            let (real, aff, rz, user_id) = {
                let t = self.task(id);
                (t.real_activity.clone(), t.affinity.clone(), t.resize_mode != resize_mode::UNRESIZEABLE, t.user_id)
            };
            self.push(Effect::TaskCreated { task: id, real_activity: real, affinity: aff, resizeable: rz, user_id });
            self.push(Effect::PipModeChanged { task: id, pinned: true });
            self.push(Effect::ActivityPinned { task: id, package: pkg.clone(), user_id: user });
            // bi-directional link between the original and the pinned task
            self.task_mut(src).child_pip_task = Some(id);
            self.reparent_activity(r, id, usize::MAX);
            id
        };
        self.rec_mut(r).enter_pip_on_task_switch = false;
        // the activity stays visible in its window (the shell may have hidden the task it came from a moment ago)
        if !self.rec(r).visible_requested {
            self.set_visibility(r, true);
        }
        self.mutations += 1;
        // the pinned task is the top-most always-on-top one
        self.keep_pinned_on_top();
        // `notifyActivityPipModeChanged`
        if single {
            self.push(Effect::PipModeChanged { task: pinned, pinned: true });
            self.push(Effect::ActivityPinned { task: pinned, package: pkg, user_id: user });
        }
        self.push(Effect::PipParamsChanged { task: pinned });
        self.push(Effect::TaskChanged { task: pinned });
        // the activity learns it is pinned (`updatePictureInPictureMode`): a configuration change with the new windowing mode
        self.apply_config_to_task(pinned);
    }

    /// Re-establish "the pinned task is the last of the z-order" (`WindowConfiguration.isAlwaysOnTop`).
    pub(crate) fn keep_pinned_on_top(&mut self) {
        if let Some(p) = self.z_order.iter().copied().find(|t| self.task(*t).pip.is_some()) {
            if self.z_order.last() != Some(&p) {
                self.z_order.retain(|x| *x != p);
                self.z_order.push(p);
                self.mutations += 1;
            }
        }
    }

    /// `ActivityStarter` end of `startActivityInner`: "If Activity's launching into PiP, move the mStartActivity immediately
    /// to pinned mode. Note that mStartActivity and source should be in the same Task at this point."
    pub(crate) fn launch_into_pip(&mut self, r: ActivityToken, source: Option<ActivityToken>, params: PictureInPictureParams) {
        let Some(s) = source else { return };
        if !self.in_history(r) || !self.in_history(s) || self.rec(r).task != self.rec(s).task {
            return;
        }
        // an activity started from the PiP window stays in it (nothing to pin it out of)
        if self.rec(r).task.is_some_and(|t| self.task_in_pip(t)) {
            return;
        }
        let host = self.rec(s).task;
        {
            let rr = self.rec_mut(r);
            rr.pip_args = params;
            rr.launch_into_pip = true;
        }
        if !self.cfg.pip.supported || !info_supports_pip(&self.rec(r).info) {
            return;
        }
        if !self.policy.check_pip_app_op(self.rec(r).info.uid, self.rec(r).info.package_name()) {
            return;
        }
        // `adjustPictureInPictureParamsIfNeeded(sourceRecord.getBounds())`
        if let (Some(h), Some(t)) = (self.rec(r).pip_args.source_rect_hint, host) {
            let b = self.task(t).config.bounds;
            self.rec_mut(r).pip_args.source_rect_hint = Some([h[0] + b[0], h[1] + b[1], h[2] + b[0], h[3] + b[1]]);
        }
        self.move_activity_to_pinned_task(r, host);
    }

    /// `TaskFragment.startPausing`: should `prev`, which is about to pause because the user leaves it, enter PiP instead of
    /// just pausing (auto-enter)? Called with `resuming` = the activity that takes over (`None`: the shell hides the task).
    /// Returns `(auto_pip_done, pause_immediately_override)`.
    pub(crate) fn maybe_auto_pip(&mut self, prev: ActivityToken, resuming: Option<ActivityToken>, user_leaving: bool) -> bool {
        // `resumingOccludesParent`: a shell that hides the task has nothing translucent over it
        let occludes = resuming.map(|r| !self.rec(r).info.translucent).unwrap_or(true);
        if !(user_leaving && occludes && self.rec(prev).enter_pip_on_task_switch) {
            return false;
        }
        // beforeStopping = userLeaving
        if !self.check_enter_pip_state(prev, user_leaving) || !self.rec(prev).pip_args.is_auto_enter_enabled() {
            return false;
        }
        self.rec_mut(prev).pause_pending_for_pip = true;
        let params = self.rec(prev).pip_args.clone();
        let did = self.enter_pip(prev, &params, false, true);
        self.rec_mut(prev).pause_pending_for_pip = false;
        did
    }

    // =====================================================================================
    // the pinned window: bounds
    // =====================================================================================

    /// The aspect ratio changed: resize around the centre, keeping `PipSizeSpec.getSizeForAspectRatio`'s share of the max size.
    fn resize_pip_for_aspect(&mut self, tid: TaskId, aspect: f32) {
        let cfg = self.cfg.pip.clone();
        let display = self.pip_display();
        let old = self.task(tid).config.bounds;
        let (ow, oh) = ((old[2] - old[0]).max(1), (old[3] - old[1]).max(1));
        let spec = PipSizeSpec { cfg: &cfg, display };
        // `PhoneSizeSpecSource.getSizeForAspectRatio`
        let cur_aspect = ow as f32 / oh as f32;
        let cur_max = spec.max_size(cur_aspect);
        let pct = ow as f32 / cur_max.0.max(1) as f32;
        let new_max = spec.max_size(aspect);
        let mut w = (new_max.0 as f32 * pct + 0.5).floor() as i32;
        let mut h = (new_max.1 as f32 * pct + 0.5).floor() as i32;
        let min_edge = (cfg.default_min_size_dp as f32 * display.density_dpi.max(1) as f32 / 160.0 + 0.5).floor() as i32;
        if w < min_edge && aspect <= 1.0 {
            w = min_edge;
            h = (w as f32 / aspect + 0.5).floor() as i32;
        } else if h < min_edge && aspect > 1.0 {
            h = min_edge;
            w = (h as f32 * aspect + 0.5).floor() as i32;
        }
        let nb = match cfg.placement {
            PipPlacement::Detached => [old[0], old[1], old[0] + w, old[1] + h],
            PipPlacement::OnDisplay => {
                // keep the centre, stay inside the inset display
                let ib = [display.bounds[0] + display.insets[0], display.bounds[1] + display.insets[1], display.bounds[2] - display.insets[2], display.bounds[3] - display.insets[3]];
                let (cx, cy) = ((old[0] + old[2]) / 2, (old[1] + old[3]) / 2);
                let mut l = cx - w / 2;
                let mut t = cy - h / 2;
                l = l.min(ib[2] - w).max(ib[0]);
                t = t.min(ib[3] - h).max(ib[1]);
                [l, t, l + w, t + h]
            }
        };
        self.set_pinned_bounds(tid, nb);
    }

    fn set_pinned_bounds(&mut self, tid: TaskId, b: [i32; 4]) {
        let density = self.task(tid).config.density_dpi.max(1) as i64;
        {
            let t = self.task_mut(tid);
            t.config.bounds = b;
            t.config.windowing_mode = WINDOWING_MODE_PINNED;
            t.config.screen_width_dp = ((b[2] - b[0]).max(1) as i64 * 160 / density) as i32;
            t.config.screen_height_dp = ((b[3] - b[1]).max(1) as i64 * 160 / density) as i32;
        }
        self.mutations += 1;
        self.apply_config_to_task(tid);
        self.push(Effect::PipParamsChanged { task: tid });
    }

    /// Shell input: the user moved or resized the PiP window (`PipTaskOrganizer` finished a resize/move: the pinned
    /// task's bounds change). The windowing mode stays pinned. `false` when `task` is not the pinned task.
    pub fn pip_set_bounds(&mut self, task: TaskId, bounds: [i32; 4]) -> bool {
        if !self.task_in_pip(task) {
            return false;
        }
        if self.task(task).config.bounds != bounds {
            self.set_pinned_bounds(task, bounds);
        }
        self.settle();
        true
    }

    /// Shell input: stash / unstash the PiP window at the screen edge (`PictureInPictureUiState.isStashed` -> the activity).
    pub fn pip_set_stashed(&mut self, task: TaskId, stashed: bool) -> bool {
        let Some(p) = self.tasks.get_mut(&task).and_then(|t| t.pip.as_mut()) else { return false };
        if p.stashed == stashed {
            return true;
        }
        p.stashed = stashed;
        if let Some(a) = self.top_non_finishing(task) {
            if let Some(app) = self.app_of(a) {
                self.push(Effect::PipUiState { app, token: a, stashed, transitioning_to_pip: false });
            }
        }
        self.settle();
        true
    }

    // =====================================================================================
    // leaving
    // =====================================================================================

    /// Shell input: the user pressed *expand* (or tapped the window): `Task.setRootTaskWindowingMode(UNDEFINED)`. The activity
    /// goes back to the task it came from (on top, which comes to the front), or the pinned task itself is restored to its
    /// previous windowing mode and bounds. The app gets `onPictureInPictureModeChanged(false)` with the configuration.
    pub fn pip_expand(&mut self, task: TaskId) -> bool {
        let Some(tid) = self.any_task(task) else { return false };
        let Some(pip) = self.task(tid).pip.clone() else { return false };
        let top = self.top_non_finishing(tid);
        // `Task.setWindowingMode`: the PiP state of the task ends
        self.task_mut(tid).pip = None;
        self.push(Effect::PipModeChanged { task: tid, pinned: false });
        self.push(Effect::ActivityUnpinned);
        match (top, pip.last_parent.filter(|p| self.tasks.get(p).is_some_and(|t| t.attached))) {
            (Some(a), Some(parent)) => {
                // `movePinnedActivityToOriginalTask`: reparent on top, reset the activity's windowing mode, bring the task to front
                self.task_mut(tid).config = pip.restore.clone();
                self.task_mut(parent).child_pip_task = None;
                self.reparent_activity(a, parent, usize::MAX);
                self.user_leaving = false;
                self.move_task_to_front_internal(parent, "movePinnedActivityToOriginalTask");
                self.apply_config_to_task(parent);
            }
            _ => {
                // a single activity task (or its old parent is gone): restore the mode and bounds it had
                let t = self.task_mut(tid);
                t.config.windowing_mode = pip.restore.windowing_mode;
                t.config.bounds = pip.restore.bounds;
                t.config.screen_width_dp = pip.restore.screen_width_dp;
                t.config.screen_height_dp = pip.restore.screen_height_dp;
                t.visible = true;
                self.mutations += 1;
                self.apply_config_to_task(tid);
                self.move_task_to_front_internal(tid, "pip-expand");
            }
        }
        self.settle();
        true
    }

    /// Shell input: the user pressed *close* on the PiP window (`PipTaskOrganizer` removes the pinned task): the activity is
    /// finished (`onStop`, `onDestroy`), the task goes. `false` when `task` is not the pinned task.
    pub fn pip_close(&mut self, task: TaskId) -> bool {
        if !self.task_in_pip(task) {
            return false;
        }
        self.remove_task_internal(task, true, "pip-close");
        self.settle();
        true
    }

    /// `Task.clearPinnedTaskIfNeed`: removing the task an activity was pinned out of removes the pinned task too.
    pub(crate) fn clear_pinned_child(&mut self, tid: TaskId) {
        if let Some(c) = self.tasks.get(&tid).and_then(|t| t.child_pip_task) {
            self.tasks.get_mut(&tid).unwrap().child_pip_task = None;
            if self.tasks.contains_key(&c) {
                self.remove_task_internal(c, true, "clearPinnedTaskIfNeed");
            }
        }
    }

    /// The task that was pinned ends (removed or emptied): the shell is told and the activity-unpinned callback fires.
    pub(crate) fn pinned_task_gone(&mut self, tid: TaskId) {
        if let Some(pip) = self.tasks.get(&tid).and_then(|t| t.pip.clone()) {
            let t = self.task_mut(tid);
            t.pip = None;
            // a task that lives on (recents) is no longer pinned
            t.config.windowing_mode = pip.restore.windowing_mode;
            t.config.bounds = pip.restore.bounds;
            self.push(Effect::PipModeChanged { task: tid, pinned: false });
            self.push(Effect::ActivityUnpinned);
        }
        // the old parent no longer has a child
        let parents: Vec<TaskId> = self.tasks.iter().filter(|(_, t)| t.child_pip_task == Some(tid)).map(|(i, _)| *i).collect();
        for p in parents {
            self.task_mut(p).child_pip_task = None;
        }
    }
}
