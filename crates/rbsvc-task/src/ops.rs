//! Operations of `TaskService` that the binder faces and the shell share (the rest of the
//! `ActivityTaskManagerService` surface: permissions, app tasks, configuration, root task infos).

use std::sync::Arc;

use rbabi_app::Configuration as WireConfig;
use rbabi_base::Rect;
use rbabi_intent::{Bundle, Intent as WireIntent, Uri};
use rbabi_lifecycle::*;
use rbbinder::{Remotable, SpIBinder, Status};
use rbifaces::r#gen::android::app::i_app_task::{AppTaskStub, IAppTask};
use rbtask::{Caller, Configuration as CoreConfig, TaskId, Uid};

use crate::acc::AccBinder;
use crate::atm::{AtmBinder, IntentSenderResolver};
use crate::convert::*;
use crate::service::*;

impl TaskService {
    /// `ActivityManagerService.enforceCallingPermission`: system and root pass; everybody else is asked.
    pub fn enforce_permission(&self, permission: &str, what: &str) -> Result<(), Status> {
        let (pid, uid) = (rbbinder::calling_pid(), rbbinder::calling_uid() as Uid);
        if uid == rbtask::ROOT_UID || uid == rbtask::SYSTEM_UID || self.inner.hosts.permissions.check_permission(permission, pid, uid) {
            return Ok(());
        }
        Err(Status::security(format!("Permission Denial: {what} from pid={pid}, uid={uid} requires {permission}")))
    }

    fn ensure_binders(&self) {
        let mut c = self.inner.controller.lock().unwrap_or_else(|e| e.into_inner());
        if c.is_none() {
            *c = Some(AccBinder::new(self.clone()).into_binder());
        }
        drop(c);
        let mut a = self.inner.atm.lock().unwrap_or_else(|e| e.into_inner());
        if a.is_none() {
            *a = Some(AtmBinder::new(self.clone()).into_binder());
        }
    }

    /// The `android.app.IActivityTaskManager` binder (the service `activity_task`).
    pub fn atm_binder(&self) -> SpIBinder {
        self.ensure_binders();
        self.inner.atm.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap()
    }

    /// The per-system `android.app.IActivityClientController` binder (`getActivityClientController`, and what a
    /// first `LaunchActivityItem` carries).
    pub fn controller_binder(&self) -> Option<SpIBinder> {
        self.ensure_binders();
        self.inner.controller.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set_intent_sender_resolver(&self, r: Arc<dyn IntentSenderResolver>) {
        *self.inner.intent_senders.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
    }

    /// Stops the timer thread (and nothing else: the service stays usable).
    pub fn shutdown(&self) {
        self.inner.shutdown.store(true, std::sync::atomic::Ordering::Relaxed);
        self.with_state(|_| {});
    }

    /// Sizes of the side tables `(intents, wire infos, saved states)`, for tests and dumps.
    pub fn side_table_sizes(&self) -> (usize, usize, usize) {
        let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        (st.x.intents.len(), st.x.infos.len(), st.x.saved.len())
    }

    pub fn remove_all_visible_recent_tasks(&self) {
        self.with_state(|st| st.core.0.remove_all_visible_recent_tasks());
    }

    /// The shell/default configuration changed through `IActivityTaskManager.updateConfiguration`.
    pub fn update_configuration(&self, w: &WireConfig) {
        let cur = self.with_core(|_| ());
        let _ = cur;
        let base = { self.inner.state.lock().unwrap_or_else(|e| e.into_inner()).x.default_cfg.clone() };
        self.set_default_configuration(config_from_wire(&base, w));
    }

    /// The display's size (pixels) and density as the host sees them (desktop windows: the focused window and the output's scale): what NEW
    /// tasks start with (`LaunchActivityItem.curConfig`), and the density every task takes. The dp sizes of tasks that already exist follow
    /// from the next [`TaskService::resize_task`] of each.
    pub fn set_display(&self, width_px: i32, height_px: i32, density_dpi: i32) {
        self.set_display_layout(width_px, height_px, density_dpi, &[]);
    }

    /// The window bounds of a task.
    pub fn task_bounds(&self, task: TaskId) -> Rect {
        let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let c = st.x.task_cfg.get(&task).unwrap_or(&st.x.default_cfg);
        Rect::new(c.bounds[0], c.bounds[1], c.bounds[2], c.bounds[3])
    }

    /// `resizeTask`: new bounds for the task's window; the dp sizes follow from the density.
    pub fn resize_task(&self, task: TaskId, bounds: Rect) {
        // hostile bounds (overflow, empty, absurd) are ignored
        let (w, h) = ((bounds.right as i64 - bounds.left as i64), (bounds.bottom as i64 - bounds.top as i64));
        if w <= 0 || h <= 0 || w > 100_000 || h > 100_000 {
            return;
        }
        let base = {
            let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            st.x.task_cfg.get(&task).cloned().unwrap_or_else(|| st.x.default_cfg.clone())
        };
        let mut c: CoreConfig = base;
        c.bounds = [bounds.left, bounds.top, bounds.right, bounds.bottom];
        // density is the display's, never a task's own
        c.density_dpi = self.inner.state.lock().unwrap_or_else(|e| e.into_inner()).x.default_cfg.density_dpi;
        let d = c.density_dpi.max(1);
        c.screen_width_dp = (w * 160 / d as i64) as i32;
        c.screen_height_dp = (h * 160 / d as i64) as i32;
        self.set_task_configuration(task, c);
    }

    /// [`resize_task`](Self::resize_task) with the density of THIS window (an output with another scale): bounds, dp sizes and density of the one
    /// task change, nothing else (the display and the other tasks are left alone: freeform windows are independent).
    pub fn resize_task_with_density(&self, task: TaskId, bounds: Rect, density_dpi: i32) {
        let (w, h) = ((bounds.right as i64 - bounds.left as i64), (bounds.bottom as i64 - bounds.top as i64));
        if w <= 0 || h <= 0 || w > 100_000 || h > 100_000 {
            return;
        }
        let mut c: CoreConfig = {
            let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            st.x.task_cfg.get(&task).cloned().unwrap_or_else(|| st.x.default_cfg.clone())
        };
        c.bounds = [bounds.left, bounds.top, bounds.right, bounds.bottom];
        c.density_dpi = density_dpi.max(1);
        let d = c.density_dpi as i64;
        c.screen_width_dp = (w * 160 / d) as i32;
        c.screen_height_dp = (h * 160 / d) as i32;
        self.set_task_configuration(task, c);
    }

    /// `back` on the top resumed activity (what the shell sends for a back gesture).
    pub fn back_on_focused(&self) {
        self.with_state(|st| {
            if let Some(a) = st.core.0.top_resumed_activity() {
                st.core.0.on_back_pressed(a);
            }
        });
    }

    fn root_info(task: TaskInfo, st: &State, position: i32) -> RootTaskInfo {
        let bounds = {
            let c = st.x.task_cfg.get(&task.task_id).unwrap_or(&st.x.default_cfg);
            Rect::new(c.bounds[0], c.bounds[1], c.bounds[2], c.bounds[3])
        };
        let name = task.real_activity.as_ref().map(|c| c.flatten_to_short_string()).unwrap_or_default();
        RootTaskInfo {
            bounds,
            child_task_ids: vec![task.task_id],
            child_task_names: vec![name],
            child_task_bounds: vec![bounds],
            child_task_user_ids: vec![task.user_id],
            visible: task.is_visible,
            position,
            task,
        }
    }

    /// `getAllRootTaskInfos`: every task is its own root task (one task = one shell window), top of the z-order first.
    pub fn all_root_task_infos(&self) -> Vec<RootTaskInfo> {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let ids: Vec<TaskId> = st.core.0.task_z_order().into_iter().rev().collect();
        let mut out = Vec::new();
        for (pos, id) in ids.into_iter().enumerate() {
            if let Some(ti) = self.make_task_info(&mut st, id) {
                out.push(Self::root_info(ti, &st, (pos as i32).max(0)));
            }
        }
        out
    }

    pub fn focused_root_task_info(&self) -> Option<RootTaskInfo> {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let t = st.core.0.focused_task()?;
        let ti = self.make_task_info(&mut st, t)?;
        Some(Self::root_info(ti, &st, 0))
    }

    /// `getAppTasks(callingPackage)`: an `IAppTask` per task of the caller's uid.
    pub fn app_tasks(&self, calling_package: &str, uid: Uid) -> Vec<SpIBinder> {
        // `RecentTasks.getAppTasksList`: tasks of the caller's uid whose BASE INTENT's component is in the calling package ("we don't
        // need to verify callingPackage, because we are also limiting to callingUid" - but the package is still compared)
        let ids: Vec<TaskId> = {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let all = st.core.0.task_z_order();
            all.into_iter()
                .filter(|t| {
                    self.make_task_info(&mut st, *t)
                        .map(|i| {
                            i.effective_uid == uid
                                && i.base_intent.as_ref().and_then(|b| b.component.as_ref()).is_some_and(|c| c.package_name() == calling_package)
                        })
                        .unwrap_or(false)
                })
                .collect()
        };
        ids.into_iter()
            .map(|t| AppTaskStub::new(AppTaskImpl { svc: self.clone(), task: t, calling_uid: uid }).into_binder())
            .collect()
    }

    /// `startNextMatchingActivity`: starts the next activity that matches `intent` after the caller's own
    /// component, handing it the caller's result target (`FLAG_ACTIVITY_FORWARD_RESULT`). The caller activity
    /// is not marked finishing meanwhile (the core has no such hook).
    pub fn start_next_matching_activity(&self, calling: &SpIBinder, intent: &WireIntent, options: Option<&Bundle>) -> Result<bool, Status> {
        let Some(token) = self.activity_for_binder(calling) else { return Ok(false) };
        let (comp, orig, uid, pkg) = self.with_core(|c| {
            (
                c.activity_component(token),
                c.activity_intent(token),
                c.get_launched_from_uid(token),
                c.get_launched_from_package(token),
            )
        });
        let (Some(comp), Some(orig)) = (comp, orig) else { return Ok(false) };
        let mut i = intent.clone();
        // "The caller is not allowed to change the data"
        i.data = orig.data.as_deref().map(Uri::parse);
        i.mime_type = orig.mime_type.clone();
        i.component = None;
        let matches = self.inner.hosts.resolver.query_activities(&i, None, 0, 0);
        let mut next = None;
        for (n, m) in matches.iter().enumerate() {
            if info_component(m) == comp {
                next = matches.get(n + 1).map(info_component);
                break;
            }
        }
        let Some(next) = next else { return Ok(false) };
        i.set_component(Some(comp_to_wire(&next)));
        i.flags &= !((rbtask::flags::FORWARD_RESULT | rbtask::flags::CLEAR_TOP | rbtask::flags::MULTIPLE_TASK | rbtask::flags::NEW_TASK) as i32);
        i.flags |= rbtask::flags::FORWARD_RESULT as i32;
        let caller = Caller::new(rbbinder::calling_pid(), uid, pkg.as_deref().unwrap_or(""));
        let res = self.start_resolved(
            caller,
            StartArgs {
                caller_thread: None,
                calling_package: pkg.as_deref().unwrap_or(""),
                intent: &i,
                resolved_type: None,
                result_to: Some(calling),
                result_who: None,
                request_code: -1,
                start_flags: 0,
                options,
                user_id: 0,
                in_task: None,
            },
        )?;
        Ok(res == rbtask::start::START_SUCCESS)
    }

    /// `startActivityIntentSender`: needs the `PendingIntent` store; without a resolver it is unsupported.
    #[allow(clippy::too_many_arguments)]
    pub fn start_activity_intent_sender(
        &self,
        caller: Option<&SpIBinder>,
        target: Option<&SpIBinder>,
        fill_in: Option<&WireIntent>,
        resolved_type: Option<&str>,
        result_to: Option<&SpIBinder>,
        result_who: Option<&str>,
        request_code: i32,
        flags_mask: i32,
        flags_values: i32,
        options: Option<&Bundle>,
    ) -> Result<i32, Status> {
        let resolver = self.inner.intent_senders.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(resolver) = resolver else {
            return Err(Status::unsupported("IActivityTaskManager.startActivityIntentSender: no IntentSenderResolver"));
        };
        let Some(target) = target else { return Err(Status::null_pointer("target is null")) };
        let Some((intent, uid, pkg)) = resolver.resolve(target, fill_in, resolved_type, flags_mask, flags_values) else {
            return Ok(rbtask::start::START_CANCELED);
        };
        let _ = caller;
        let caller = Caller::new(rbbinder::calling_pid(), uid, &pkg);
        self.start_resolved(
            caller,
            StartArgs {
                caller_thread: None,
                calling_package: &pkg,
                intent: &intent,
                resolved_type,
                result_to,
                result_who,
                request_code,
                start_flags: 0,
                options,
                user_id: 0,
                in_task: None,
            },
        )
    }
}

/// `IAppTask` of one task (`com.android.server.wm.AppTaskImpl`): handed out by `getAppTasks()` to the calling uid, which is the
/// only uid (besides system and root) allowed to use it.
pub struct AppTaskImpl {
    svc: TaskService,
    task: TaskId,
    /// `mCallingUid`: the uid that called `getAppTasks()`.
    calling_uid: Uid,
}

/// `TaskMoveRequestHandler` / `TaskWindowingLayerRequestHandler` result codes and bundle keys.
mod move_result {
    pub const FAILED_BAD_STATE: i32 = 1;
    pub const FAILED_NONEXISTENT_DISPLAY: i32 = 3;
    pub const FAILED_IMMOVABLE_TASK: i32 = 5;
    pub const FAILED_NO_PERMISSIONS: i32 = 6;
    pub const RESULT_KEY: &str = "result";
}

impl AppTaskImpl {
    /// `checkCallerOrSystemOrRoot`.
    fn check_caller(&self) -> rbbinder::Result<()> {
        let uid = rbbinder::calling_uid() as Uid;
        if self.calling_uid != uid && uid != rbtask::SYSTEM_UID && uid != rbtask::ROOT_UID {
            return Err(Status::security(format!("Caller {} does not match caller of getAppTasks(): {}", self.calling_uid, uid)));
        }
        Ok(())
    }

    fn unknown_task(&self) -> Status {
        Status::illegal_argument(format!("Unable to find task ID {}", self.task))
    }

    /// `IRemoteCallback.sendResult(Bundle{result[, ...]})`; a dead or null callback is ignored.
    fn report(callback: &SpIBinder, result: i32) {
        use rbifaces::r#gen::android::os::i_remote_callback::{IRemoteCallback, RemoteCallbackProxy};
        let mut b = rbabi_intent::Bundle::new();
        b.put_int(move_result::RESULT_KEY, result);
        let _ = RemoteCallbackProxy::new(callback.clone()).send_result(&b);
    }
}

impl IAppTask for AppTaskImpl {
    fn finish_and_remove_task(&self) -> rbbinder::Result<()> {
        self.check_caller()?;
        if self.svc.remove_task(self.task) {
            Ok(())
        } else {
            Err(self.unknown_task())
        }
    }

    fn get_task_info(&self) -> rbbinder::Result<RecentTaskInfo> {
        self.check_caller()?;
        self.svc.recent_task_info(self.task).ok_or_else(|| self.unknown_task())
    }

    fn move_to_front(&self, _app: &SpIBinder, pkg: &str) -> rbbinder::Result<()> {
        self.check_caller()?;
        self.svc.check_calling_package(rbbinder::calling_uid() as Uid, pkg)?;
        // `startActivityFromRecents(taskId)`: brings a task with a root activity to the front, restarts one without activities. The
        // background-activity-start verdict is not modelled: the task belongs to the caller's own uid (checked above).
        self.svc.start_activity_from_recents(self.task).map(|_| ())
    }

    fn move_task_to(&self, display_id: i32, _b: &Rect, cb: &SpIBinder) -> rbbinder::Result<()> {
        self.check_caller()?;
        let (pid, uid) = (rbbinder::calling_pid(), rbbinder::calling_uid() as Uid);
        let result = if uid != rbtask::SYSTEM_UID
            && uid != rbtask::ROOT_UID
            && !self.svc.inner.hosts.permissions.check_permission("android.permission.REPOSITION_SELF_WINDOWS", pid, uid)
        {
            move_result::FAILED_NO_PERMISSIONS
        } else if !self.svc.with_core(|c| c.task_exists(self.task)) {
            move_result::FAILED_BAD_STATE
        } else if display_id != 0 && display_id != -1 {
            // INVALID_DISPLAY (-1) means "the task's own display"; there is only the default display
            move_result::FAILED_NONEXISTENT_DISPLAY
        } else {
            // every task is fullscreen: not freeform and not `SELF_MOVABLE_ALLOWED`
            move_result::FAILED_IMMOVABLE_TASK
        };
        Self::report(cb, result);
        Ok(())
    }

    fn start_activity(
        &self,
        who: &SpIBinder,
        pkg: &str,
        _feature: &str,
        intent: &WireIntent,
        resolved_type: &str,
        options: &Bundle,
    ) -> rbbinder::Result<i32> {
        self.check_caller()?;
        let uid = rbbinder::calling_uid() as Uid;
        self.svc.check_calling_package(uid, pkg)?;
        if !self.svc.with_core(|c| c.task_attached(self.task) || c.task_in_recents(self.task)) {
            return Err(self.unknown_task());
        }
        if self.svc.inner.directory.by_thread(who).is_none() {
            return Err(Status::illegal_argument("Bad app thread"));
        }
        self.svc.start_activity_binder(StartArgs {
            caller_thread: Some(who),
            calling_package: pkg,
            intent,
            resolved_type: Some(resolved_type).filter(|s| !s.is_empty()),
            result_to: None,
            result_who: None,
            request_code: -1,
            start_flags: 0,
            options: Some(options),
            user_id: (uid / rbtask::PER_USER_RANGE) as i32,
            in_task: Some(self.task),
        })
    }

    fn set_exclude_from_recents(&self, exclude: bool) -> rbbinder::Result<()> {
        self.check_caller()?;
        if self.svc.set_task_exclude_from_recents(self.task, exclude) {
            Ok(())
        } else {
            Err(self.unknown_task())
        }
    }

    fn request_windowing_layer(&self, _layer: i32, cb: &SpIBinder) -> rbbinder::Result<()> {
        self.check_caller()?;
        // `AppTaskImpl.requestWindowingLayer` itself is a stub in android16-qpr2 ("TODO(b/443206707)"): always "bad state"
        Self::report(cb, move_result::FAILED_BAD_STATE);
        Ok(())
    }
}

#[allow(dead_code)]
fn _unused(_: Arc<dyn Remotable>) {}

// ---- the activity-client entry points --------------------------------------------------------

impl TaskService {
    /// `activityStopped(token, state, persistentState, ...)`: remember the saved state, tell the core.
    pub fn activity_stopped(&self, t: rbtask::ActivityToken, state: Option<Bundle>, persistent: Option<rbabi_intent::PersistableBundle>) {
        self.with_state(|st| {
            let handle = if state.is_some() || persistent.is_some() {
                if let Some(old) = st.x.saved_by_token.remove(&t) {
                    st.x.saved.remove(&old);
                }
                st.x.next_state += 1;
                let h = rbtask::StateHandle(st.x.next_state);
                st.x.saved.insert(h, SavedState { bundle: state, persistent });
                st.x.saved_by_token.insert(t, h);
                Some(h)
            } else {
                None
            };
            st.core.0.activity_stopped(t, handle);
        });
    }

    /// `finishActivity(token, resultCode, resultData, finishTask)`.
    pub fn finish_activity(&self, t: rbtask::ActivityToken, code: i32, data: Option<WireIntent>, finish_task: i32) -> bool {
        // a result that carries `FLAG_GRANT_READ_URI_PERMISSION` (the document picker's: the picked file) gives the activity that asked access to those URIs
        if let Some(d) = data.as_ref().filter(|d| d.flags & 0x3 != 0) {
            if let Some((package, uid)) = self.with_state(|st| st.core.0.result_target(t)) {
                self.grant_uris(d, uid, &package, 0);
            }
        }
        self.with_state(|st| {
            let d = data.as_ref().map(|i| st.x.intents.to_core(i));
            st.core.0.finish_activity(t, code, d, finish_task)
        })
    }

    /// `navigateUpTo(token, target, resolvedType, resultCode, resultData)`.
    pub fn navigate_up_to(
        &self,
        t: rbtask::ActivityToken,
        target: WireIntent,
        resolved_type: Option<&str>,
        code: i32,
        data: Option<WireIntent>,
    ) -> Result<bool, Status> {
        let mut target = target;
        let info = self.resolve_for_start(&mut target, resolved_type, 0);
        self.with_state(|st| {
            let core_info = info.as_ref().map(|(i, tr)| {
                st.x.infos.insert(info_component(i), i.clone());
                info_to_core(i, *tr)
            });
            let ci = st.x.intents.to_core(&target);
            let d = data.as_ref().map(|i| st.x.intents.to_core(i));
            st.core.0.navigate_up_to(t, ci, core_info, code, d)
        })
        .map_err(task_error)
    }

    /// `getActivityTokenBelow`.
    pub fn activity_below(&self, t: rbtask::ActivityToken) -> Option<SpIBinder> {
        let below = self.with_core(|c| c.get_activity_token_below(t))?;
        self.token_binder(below)
    }

    /// `convertToTranslucent` / `convertFromTranslucent`: the core fixes translucency from the theme at start
    /// time, so becoming translucent later is refused (`false`), and converting back is trivially done.
    pub fn convert_translucent(&self, _t: rbtask::ActivityToken, to_translucent: bool) -> bool {
        !to_translucent
    }

    /// `setTaskDescription`.
    pub fn set_task_description(&self, t: rbtask::ActivityToken, td: TaskDescription) {
        let (info, label) = self.with_state(|st| {
            let Some(task) = st.core.0.task_of_activity(t) else { return (None, None) };
            // only the root activity of a task names it (`ActivityRecord.setTaskDescription` -> `Task.setTaskDescription`)
            let root = st.core.0.root_activity_of(task) == Some(t);
            let label = root.then(|| (task, td.label.clone().filter(|l| !l.trim().is_empty())));
            st.x.task_desc.insert(task, td);
            (self.make_running_task_info(st, task), label)
        });
        let t0 = std::time::Instant::now();
        if let Some(i) = info {
            self.notify_listeners(ListenerCall::DescriptionChanged(Box::new(i)));
        }
        let t1 = t0.elapsed();
        if let Some((task, label)) = label {
            // outside the state lock: the shell may call back
            self.inner.hosts.shell.task_label_changed(task, label.as_deref());
        }
        if t0.elapsed().as_millis() >= 20 {
            eprintln!("rbsvc-task: set_task_description: listeners {} ms, shell task_label_changed {} ms", t1.as_millis(), (t0.elapsed() - t1).as_millis());
        }
    }

    /// The label of the task's `TaskDescription` (its root activity's `setTaskDescription`), if it has one.
    pub fn task_description_label(&self, task: TaskId) -> Option<String> {
        let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.x.task_desc.get(&task).and_then(|d| d.label.clone()).filter(|l| !l.trim().is_empty())
    }

    /// The task's root component (`Task.realActivity`): the activity whose label names the window.
    pub fn task_root_component(&self, task: TaskId) -> Option<(String, String)> {
        self.with_core(|c| c.task_real_activity(task).or_else(|| c.root_activity_of(task).and_then(|a| c.activity_component(a))).map(|n| (n.package, n.class)))
    }

    /// Whether the top activity of the task handles the changes of a window resize itself (`android:configChanges` has orientation, screenSize,
    /// smallestScreenSize and screenLayout), so a resize is `onConfigurationChanged` and not a relaunch: such an app may be resized live.
    pub fn task_handles_resize(&self, task: TaskId) -> bool {
        use rbtask::config_bits::*;
        let need = ORIENTATION | SCREEN_SIZE | SMALLEST_SCREEN_SIZE | SCREEN_LAYOUT;
        self.with_core(|c| c.top_activity(task).and_then(|a| c.activity_config_changes(a)).is_some_and(|b| b & need == need))
    }

    /// `setRequestedOrientation`.
    pub fn set_requested_orientation(&self, t: rbtask::ActivityToken, orientation: i32) {
        let task = self.with_state(|st| {
            st.core.0.set_requested_orientation(t, orientation);
            st.core.0.task_of_activity(t)
        });
        if let Some(task) = task {
            self.notify_listeners(ListenerCall::RequestedOrientation { task, orientation });
        }
    }

    /// `onBackPressed(token, callback)`: the callback is told to finish if the activity has nothing to do with back.
    pub fn on_back_pressed(&self, t: rbtask::ActivityToken, callback: SpIBinder) {
        self.with_state(|st| {
            st.x.back_callbacks.insert(t, callback);
            st.core.0.on_back_pressed(t);
        });
    }

    /// The configuration of a task as an app sees it.
    pub fn task_config(&self, task: Option<TaskId>) -> WireConfig {
        let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        Self::task_wire_config(&st.x, task.unwrap_or(-1))
    }
}
