//! `ActiveServices`: start/stop/bind/unbind state machines, restart policy, foreground
//! services, background-start rules.
//!
//! Binder entry points (`IActivityManager`): `startService`, `stopService`, `bindService`,
//! `unbindService`, `publishService`, `unbindFinished`, `serviceDoneExecuting`, `stopServiceToken`,
//! `setServiceForeground`, `getForegroundServiceType`, `peekService`.

use crate::consts::*;
use crate::effects::*;
use crate::lifecycle::*;
use crate::manager::*;
use crate::records::*;
use crate::types::*;

/// Cap of the geometric service-restart back-off (one day): a service dying in a loop must not overflow the delay arithmetic.
const MAX_RESTART_DELAY: Millis = 86_400_000;

const PERM_FOREGROUND_SERVICE: &str = "android.permission.FOREGROUND_SERVICE";
const PERM_START_FGS_FROM_BG: &str = "android.permission.START_FOREGROUND_SERVICES_FROM_BACKGROUND";
const PERM_START_ACTIVITIES_FROM_BG: &str = "android.permission.START_ACTIVITIES_FROM_BACKGROUND";
const PERM_MANAGE_ACTIVITY_TASKS: &str = "android.permission.MANAGE_ACTIVITY_TASKS";

/// `IActivityManager.startService` arguments.
#[derive(Debug, Clone)]
pub struct StartServiceRequest {
    /// The calling app (resolved from the `IApplicationThread`), or `None` for a system caller.
    pub caller: Option<ProcId>,
    pub intent: IntentRef,
    pub calling_pid: Pid,
    pub calling_uid: Uid,
    pub calling_package: String,
    /// `startForegroundService` (`requireForeground`).
    pub require_foreground: bool,
    pub user: UserId,
    pub instance_name: Option<String>,
    /// `Intent.FLAG_FROM_BACKGROUND` on the intent.
    pub from_background: bool,
    /// The system starts the app's process to bind a service of it (`JobServiceContext`'s `bindServiceAsUser`): a bind is never
    /// subject to the background-start check of plain starts (AOSP `bringUpServiceLocked` only checks `startRequested` services),
    /// so the stand-in start skips it. A user's background restriction (forced standby) still applies.
    pub system_bind: bool,
}

impl StartServiceRequest {
    pub fn new(caller: Option<ProcId>, intent: IntentRef, uid: Uid, pid: Pid, package: &str) -> Self {
        Self {
            caller,
            intent,
            calling_pid: pid,
            calling_uid: uid,
            calling_package: package.to_string(),
            require_foreground: false,
            user: user_id_of(uid),
            instance_name: None,
            from_background: false,
            system_bind: false,
        }
    }
}

/// What `startService` returns to the app (`ComponentName` or null) *after* `ContextImpl`'s
/// interpretation: the adapter maps each variant back to the exact `ComponentName` AMS returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartServiceOutcome {
    /// The service component (the intent resolved and the start was accepted).
    Started(ComponentName),
    /// `null`: no such service, or the start was silently refused (`APP_START_MODE_DELAYED`,
    /// restricted FGS start for pre-S apps...).
    Null,
    /// `ComponentName("!", message)`: `ContextImpl` throws `SecurityException(message)`
    /// (`message` is the missing permission, or "private to package").
    SecurityException(String),
    /// `ComponentName("?", message)`: `ContextImpl` throws `IllegalStateException("Not allowed
    /// to start service ...: " + message)` (background start refused).
    IllegalState(String),
    /// `ComponentName("!!", message)`: `ContextImpl` throws `SecurityException` too.
    NotAllowedBySystem(String),
}

#[derive(Debug, Clone)]
pub struct BindServiceRequest {
    pub caller: ProcId,
    pub intent: IntentRef,
    /// The client's `IServiceConnection` binder.
    pub connection: ConnHandle,
    /// `Context.BIND_*` (long).
    pub flags: u64,
    pub instance_name: Option<String>,
    pub calling_package: String,
    pub calling_pid: Pid,
    pub calling_uid: Uid,
    pub user: UserId,
    /// The `Activity` token the bind is associated with is currently visible
    /// (`BIND_ADJUST_WITH_ACTIVITY`).
    pub activity_visible: bool,
    pub from_background: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindOutcome {
    /// `bindService` returned 1.
    Bound,
    /// 0: no such service (or too many connections, or the start failed).
    NotFound,
    /// -1: not allowed (`SecurityException: Not allowed to bind to service`).
    PermissionDenied,
}

/// Result of resolving an intent to a service record (`ServiceLookupResult`).
enum Lookup {
    Found(ServiceId),
    NotFound,
    /// `record == null`: the permission that is missing (or `None` for "private to package").
    Denied(Option<String>),
}

impl ProcessManager {
    // ======================================================================================
    // startService / stopService
    // ======================================================================================

    /// `IActivityManager.startService` / `startForegroundService`.
    pub fn start_service(&mut self, now: Millis, req: StartServiceRequest) -> ProcResult<StartServiceOutcome> {
        self.op(now, |m| m.start_service_inner(req))
    }

    fn caller_is_fg(&self, caller: Option<ProcId>) -> ProcResult<bool> {
        match caller {
            Some(c) => match self.procs.get(&c) {
                Some(p) => Ok(p.state.set_sched_group != SCHED_GROUP_BACKGROUND),
                None => Err(ProcError::Security("Unable to find app for caller".to_string())),
            },
            None => Ok(true),
        }
    }

    fn start_service_inner(&mut self, req: StartServiceRequest) -> ProcResult<StartServiceOutcome> {
        let caller_fg = self.caller_is_fg(req.caller)?;
        let sid = match self.retrieve_service(
            &req.intent,
            req.instance_name.as_deref(),
            req.user,
            req.calling_uid,
            req.calling_pid,
            true,
        ) {
            Lookup::Found(s) => s,
            Lookup::NotFound => return Ok(StartServiceOutcome::Null),
            Lookup::Denied(p) => {
                return Ok(StartServiceOutcome::SecurityException(
                    p.unwrap_or_else(|| "private to package".to_string()),
                ));
            }
        };
        self.srm(sid).from_background_hint = req.from_background;

        // setFgsRestrictionLocked(..., isBindService=false)
        let allow = self.compute_fgs_allow(req.caller, req.calling_uid, req.calling_pid, &req.calling_package, false);
        self.srm(sid).fgs_allow_start = allow;

        let (app_uid, app_pkg, app_target, svc_user) = {
            let s = self.sr(sid);
            (s.info.app.uid, s.info.app.package_name.clone(), s.info.app.target_sdk_version, s.user_id)
        };
        if !self.perms.is_user_running(svc_user) {
            return Ok(StartServiceOutcome::Null);
        }

        let bg_launch = !self.is_uid_active(app_uid);
        let mut forced_standby = false;
        if bg_launch && self.perms.background_restricted(app_uid, &app_pkg) {
            forced_standby = true;
        }
        let mut fg_required = req.require_foreground;

        if fg_required {
            let restriction = self.is_bg_fgs_restriction_enabled(sid, req.calling_uid, req.caller);
            if self.sr(sid).fgs_allow_start == FgsAllowReason::Denied && restriction {
                let msg = format!(
                    "startForegroundService() not allowed due to mAllowStartForeground false: service {}",
                    self.sr(sid).name.flatten_short()
                );
                if self.fgs_start_exception_enabled(req.caller) {
                    self.gc_service(sid);
                    return Err(ProcError::ForegroundServiceStartNotAllowed(msg));
                }
                self.gc_service(sid);
                return Ok(StartServiceOutcome::Null);
            }
        }

        // AppOps OP_START_FOREGROUND
        let mut force_silent_abort = false;
        if fg_required {
            match self.perms.start_foreground_op_mode(app_uid, &app_pkg) {
                0 => {}
                1 => {
                    fg_required = false;
                    force_silent_abort = true;
                }
                _ => {
                    return Ok(StartServiceOutcome::NotAllowedBySystem(
                        "foreground not allowed as per app op".to_string(),
                    ));
                }
            }
        }

        // Background check for plain starts.
        if forced_standby || (!self.sr(sid).start_requested && !fg_required && !req.system_bind) {
            let allowed = self.app_start_mode(app_uid, &app_pkg, app_target, req.calling_pid, false, false, forced_standby);
            if allowed != APP_START_MODE_NORMAL {
                if allowed == APP_START_MODE_DELAYED || force_silent_abort {
                    self.gc_service(sid);
                    return Ok(StartServiceOutcome::Null);
                }
                if forced_standby && fg_required {
                    self.gc_service(sid);
                    return Ok(StartServiceOutcome::Null);
                }
                self.gc_service(sid);
                return Ok(StartServiceOutcome::IllegalState(format!(
                    "app is in background uid {}",
                    app_uid
                )));
            }
        }

        // Only require the startForeground() contract of apps that target O+.
        if app_target < SDK_O && fg_required {
            fg_required = false;
        }

        // startServiceInnerLocked
        if self.unschedule_service_restart(sid, req.calling_uid, false) {
            // START SERVICE WHILE RESTART PENDING
        }
        let now = self.now;
        {
            let s = self.srm(sid);
            s.last_activity = now;
            s.start_requested = true;
            s.delayed_stop = false;
            s.fg_required = fg_required;
            let id = s.next_start_id();
            s.pending_starts.push(StartItem {
                id,
                intent: Some(req.intent.clone()),
                task_removed: false,
                calling_uid: req.calling_uid,
                delivery_count: 0,
                done_executing_count: 0,
                delivered_time: 0,
            });
            s.created_from_fg = caller_fg;
        }
        let name = self.sr(sid).name.clone();
        if let Err(msg) = self.bring_up_service(sid, caller_fg, false) {
            return Ok(StartServiceOutcome::SecurityException(msg));
        }
        Ok(StartServiceOutcome::Started(name))
    }

    /// `IActivityManager.stopService`. Returns 1 (stopped), 0 (no such service) or -1 (not allowed).
    pub fn stop_service(
        &mut self,
        now: Millis,
        caller: Option<ProcId>,
        intent: IntentRef,
        user: UserId,
        calling_uid: Uid,
        calling_pid: Pid,
    ) -> ProcResult<i32> {
        self.op(now, |m| {
            if let Some(c) = caller {
                if !m.procs.contains_key(&c) {
                    return Err(ProcError::Security("Unable to find app for caller".to_string()));
                }
            }
            match m.retrieve_service(&intent, None, user, calling_uid, calling_pid, false) {
                Lookup::Found(sid) => {
                    m.stop_service_locked(sid);
                    Ok(1)
                }
                Lookup::Denied(_) => Ok(-1),
                Lookup::NotFound => Ok(0),
            }
        })
    }

    /// `IActivityManager.stopServiceToken` (`Service.stopSelf(startId)`): returns whether the
    /// service was stopped (false if a newer start is queued).
    pub fn stop_service_token(&mut self, now: Millis, service: ServiceId, start_id: i32) -> bool {
        self.op(now, |m| {
            if !m.services.contains_key(&service) || !m.is_current_service(service) {
                return false;
            }
            if start_id >= 0 {
                let s = m.srm(service);
                if let Some(pos) = s.delivered_starts.iter().position(|i| i.id == start_id && !i.task_removed) {
                    s.delivered_starts.drain(..=pos);
                }
                if s.last_start_id != start_id {
                    return false;
                }
            }
            let s = m.srm(service);
            s.start_requested = false;
            s.call_start = false;
            m.bring_down_service_if_needed(service, false, false);
            true
        })
    }

    fn is_current_service(&self, sid: ServiceId) -> bool {
        let s = self.sr(sid);
        self.services_by_name.get(&(s.user_id, s.name.clone())) == Some(&sid)
    }

    fn stop_service_locked(&mut self, sid: ServiceId) {
        let s = self.srm(sid);
        s.start_requested = false;
        s.call_start = false;
        self.bring_down_service_if_needed(sid, false, false);
    }

    // ======================================================================================
    // lookup
    // ======================================================================================

    /// `retrieveServiceLocked`.
    fn retrieve_service(
        &mut self,
        intent: &IntentRef,
        instance_name: Option<&str>,
        user: UserId,
        calling_uid: Uid,
        calling_pid: Pid,
        create_if_needed: bool,
    ) -> Lookup {
        let Some(info) = self.pkgs.resolve_service(intent, user) else {
            return Lookup::NotFound;
        };
        let name = match instance_name {
            Some(i) => ComponentName::new(&info.name.package, &format!("{}#{}", info.name.class, i)),
            None => info.name.clone(),
        };
        // Single-user services always live in user 0.
        let svc_user = if info.flags & SERVICE_FLAG_SINGLE_USER != 0 { USER_SYSTEM } else { user };
        // Permission checks.
        let same_uid = calling_uid == info.app.uid || calling_uid == ROOT_UID;
        if !info.exported && !same_uid && calling_uid != SYSTEM_UID {
            return Lookup::Denied(None);
        }
        if let Some(perm) = &info.permission {
            if !same_uid
                && calling_uid != SYSTEM_UID
                && !self.perms.check_permission(perm, calling_pid, calling_uid)
            {
                return Lookup::Denied(Some(perm.clone()));
            }
        }
        if let Some(&sid) = self.services_by_name.get(&(svc_user, name.clone())) {
            // Refresh the app info (component may have been updated); keep the record.
            return Lookup::Found(sid);
        }
        if !create_if_needed {
            return Lookup::NotFound;
        }
        let sid = ServiceId(self.next_service);
        self.next_service += 1;
        let now = self.now;
        let rec = ServiceRecord {
            id: sid,
            name: name.clone(),
            process_name: info.process_name.clone(),
            info,
            user_id: svc_user,
            intent: intent.clone(),
            app: None,
            isolation_host_proc: None,
            start_requested: false,
            delayed_stop: false,
            stop_if_killed: false,
            call_start: false,
            fg_required: false,
            fg_waiting: false,
            is_foreground: false,
            foreground_id: 0,
            foreground_notification: None,
            foreground_service_type: 0,
            fgs_allow_start: FgsAllowReason::Denied,
            start_foreground_count: 0,
            created_from_fg: false,
            create_time: now,
            last_activity: now,
            restart_time: 0,
            restart_delay: 0,
            next_restart_time: 0,
            restart_count: 0,
            total_restart_count: 0,
            crash_count: 0,
            pending_starts: Vec::new(),
            delivered_starts: Vec::new(),
            last_start_id: 0,
            start_command_result: 0,
            bindings: Default::default(),
            connections: Default::default(),
            execute_nesting: 0,
            execute_fg: false,
            executing_start: 0,
            destroying: false,
            destroy_time: 0,
            keep_warming: false,
            short_fgs_start: None,
            from_background_hint: false,
        };
        self.services.insert(sid, rec);
        self.services_by_name.insert((svc_user, name), sid);
        Lookup::Found(sid)
    }

    /// Drop a record nobody references (never started, or fully torn down).
    pub(crate) fn gc_service(&mut self, sid: ServiceId) {
        let Some(s) = self.services.get(&sid) else { return };
        let current = self.services_by_name.get(&(s.user_id, s.name.clone())) == Some(&sid);
        if current && (s.start_requested || !s.connections.is_empty() || s.app.is_some()) {
            return;
        }
        if current && !s.connections.is_empty() {
            return;
        }
        if !s.connections.is_empty()
            || s.app.is_some()
            || s.destroying
            || self.pending_services.contains(&sid)
            || self.restarting_services.contains(&sid)
            || self.destroying_services.contains(&sid)
        {
            return;
        }
        if current {
            let key = (s.user_id, s.name.clone());
            self.services_by_name.remove(&key);
        }
        let bindings: Vec<BindingId> = s.bindings.values().copied().collect();
        for b in bindings {
            self.bindings.remove(&b);
        }
        self.cancel(&TimerKind::ServiceFg(sid));
        self.cancel(&TimerKind::ServiceRestart(sid));
        // nobody may keep pointing at a dropped record
        let procs: Vec<ProcId> = self.procs.keys().copied().collect();
        for p in procs {
            let pr = self.procs.get_mut(&p).unwrap();
            pr.services.running_services.remove(&sid);
            if pr.services.executing_services.remove(&sid) && pr.services.executing_services.is_empty() {
                pr.services.exec_services_fg = false;
                self.cancel(&TimerKind::ServiceExec(p));
            }
        }
        self.services.remove(&sid);
    }

    // ======================================================================================
    // FGS background-start policy
    // ======================================================================================

    /// `setFgsRestrictionLocked` (the part we can decide without the whole power-exemption
    /// machinery): may the caller start a foreground service from where it stands?
    fn compute_fgs_allow(
        &self,
        caller: Option<ProcId>,
        calling_uid: Uid,
        calling_pid: Pid,
        calling_package: &str,
        is_bind: bool,
    ) -> FgsAllowReason {
        if caller.is_none() || calling_uid == SYSTEM_UID || calling_uid == ROOT_UID {
            return FgsAllowReason::SystemUid;
        }
        if let Some(u) = self.uids.get(&calling_uid) {
            if u.set_capability & PROCESS_CAPABILITY_BFSL != 0 || u.cur_capability & PROCESS_CAPABILITY_BFSL != 0 {
                return FgsAllowReason::ProcStateTopOrBfsl;
            }
            if u.set_proc_state <= PROCESS_STATE_BOUND_TOP {
                return FgsAllowReason::ProcStateTopOrBfsl;
            }
        }
        if self.perms.check_permission(PERM_START_FGS_FROM_BG, calling_pid, calling_uid) {
            return FgsAllowReason::Permission;
        }
        if self.perms.fgs_start_allowlisted(calling_uid, calling_package) {
            return FgsAllowReason::Allowlisted;
        }
        let _ = is_bind;
        FgsAllowReason::Denied
    }

    /// `isBgFgsRestrictionEnabled`: the service and the caller both target S+ (system uid counts as S+).
    fn is_bg_fgs_restriction_enabled(&self, sid: ServiceId, calling_uid: Uid, caller: Option<ProcId>) -> bool {
        if self.sr(sid).info.app.target_sdk_version < SDK_S {
            return false;
        }
        if calling_uid == SYSTEM_UID {
            return true;
        }
        match caller.and_then(|c| self.procs.get(&c)) {
            Some(p) => p.info.target_sdk_version >= SDK_S,
            None => true,
        }
    }

    /// `FGS_START_EXCEPTION_CHANGE_ID` (enabled since S for the *caller*).
    fn fgs_start_exception_enabled(&self, caller: Option<ProcId>) -> bool {
        match caller.and_then(|c| self.procs.get(&c)) {
            Some(p) => p.info.target_sdk_version >= SDK_S,
            None => true,
        }
    }

    // ======================================================================================
    // bring up / real start
    // ======================================================================================

    /// `bringUpServiceLocked`. `Err(message)`: the service cannot be started (`"!" + message`).
    pub(crate) fn bring_up_service(&mut self, sid: ServiceId, exec_in_fg: bool, while_restarting: bool) -> Result<(), String> {
        // Already running: just deliver the new start.
        if let Some(app) = self.sr(sid).app {
            if self.procs.get(&app).map(|p| p.thread_ready()).unwrap_or(false) {
                self.send_service_args(sid, exec_in_fg);
                return Ok(());
            }
        }
        if !while_restarting && self.restarting_services.contains(&sid) {
            return Ok(());
        }
        if let Some(pos) = self.restarting_services.iter().position(|&s| s == sid) {
            self.restarting_services.remove(pos);
            self.cancel(&TimerKind::ServiceRestart(sid));
        }
        let (user, isolated, proc_name, app_info, hosting_name, from_bg, host_proc) = {
            let s = self.sr(sid);
            (
                s.user_id,
                s.info.is_isolated(),
                s.process_name.clone(),
                s.info.app.clone(),
                s.name.flatten_short(),
                s.from_background_hint,
                s.isolation_host_proc,
            )
        };
        if !self.perms.is_user_running(user) {
            let msg = format!(
                "Unable to launch app {}/{} for service {}: user {} is stopped",
                app_info.package_name, app_info.uid, hosting_name, user
            );
            self.bring_down_service(sid);
            return Err(msg);
        }

        let mut app: Option<ProcId> = if !isolated {
            self.find_process(&proc_name, app_info.uid)
        } else {
            host_proc
        };
        if let Some(a) = app {
            if self.procs.get(&a).map(|p| p.thread_ready()).unwrap_or(false) {
                self.prm(a).packages.insert(app_info.package_name.clone());
                self.real_start_service(sid, a, exec_in_fg);
                return Ok(());
            }
        }

        if app.is_none() {
            let mut hosting = HostingRecord::new(HostingType::Service, &hosting_name);
            hosting.defining_package = None;
            let mut req = StartRequest::new(&app_info, hosting);
            req.process_name = proc_name.clone();
            req.isolated = isolated;
            req.from_background = from_bg;
            // `ActiveServices.bringUpServiceLocked`: isolated services of the WebView package are forked from the WebView zygote,
            // unless they ask for their own app zygote
            if isolated && self.webview_zygote_package.as_deref() == Some(app_info.package_name.as_str()) {
                req.hosting.uses_webview_zygote = true;
            }
            if self.sr(sid).info.flags & SERVICE_FLAG_USE_APP_ZYGOTE != 0 {
                req.hosting.uses_app_zygote = true;
                req.hosting.uses_webview_zygote = false;
            }
            match self.start_process_inner(req) {
                StartOutcome::Started(p) | StartOutcome::Existing(p) => app = Some(p),
                StartOutcome::Refused(_) => {
                    let msg = format!(
                        "Unable to launch app {}/{} for service {}: process is bad",
                        app_info.package_name, app_info.uid, hosting_name
                    );
                    self.bring_down_service(sid);
                    return Err(msg);
                }
            }
            if isolated {
                self.srm(sid).isolation_host_proc = app;
            }
        }

        if !self.pending_services.contains(&sid) {
            self.pending_services.push(sid);
        }
        if self.sr(sid).delayed_stop {
            self.srm(sid).delayed_stop = false;
            if self.sr(sid).start_requested {
                self.stop_service_locked(sid);
            }
        }
        Ok(())
    }

    /// `realStartServiceLocked`.
    fn real_start_service(&mut self, sid: ServiceId, app: ProcId, exec_in_fg: bool) {
        let now = self.now;
        let thread = self.pr(app).thread.expect("real_start_service needs a thread");
        // A service moving to another process (isolated restarts) leaves the old one.
        if let Some(old) = self.sr(sid).app {
            if old != app {
                if let Some(p) = self.procs.get_mut(&old) {
                    p.services.running_services.remove(&sid);
                    p.services.executing_services.remove(&sid);
                    if p.services.executing_services.is_empty() {
                        self.cancel(&TimerKind::ServiceExec(old));
                    }
                }
                self.srm(sid).execute_nesting = 0;
            }
        }
        {
            let s = self.srm(sid);
            s.app = Some(app);
            s.restart_time = now;
            s.last_activity = now;
        }
        self.prm(app).services.running_services.insert(sid);
        self.bump_service_executing(sid, exec_in_fg);
        self.touch_lru(app);
        self.update_service_foreground(app);
        let (info, process_state) = {
            let s = self.sr(sid);
            (s.info.clone(), self.pr(app).state.set_proc_state)
        };
        self.emit(Effect::ScheduleCreateService { thread, service: sid, info, process_state });
        // r.postNotification(false): an FGS restarted with a notification re-posts it
        self.post_foreground_notification_if_any(sid);
        self.request_service_bindings(sid, exec_in_fg);

        {
            let s = self.srm(sid);
            if s.start_requested && s.call_start && s.pending_starts.is_empty() {
                let id = s.next_start_id();
                s.pending_starts.push(StartItem {
                    id,
                    intent: None,
                    task_removed: false,
                    calling_uid: 0,
                    delivery_count: 0,
                    done_executing_count: 0,
                    delivered_time: 0,
                });
            }
        }
        self.send_service_args(sid, exec_in_fg);
        if self.sr(sid).delayed_stop {
            self.srm(sid).delayed_stop = false;
            if self.sr(sid).start_requested {
                self.stop_service_locked(sid);
            }
        }
    }

    fn request_service_bindings(&mut self, sid: ServiceId, exec_in_fg: bool) {
        let bs: Vec<BindingId> = self.sr(sid).bindings.values().copied().collect();
        for b in bs.into_iter().rev() {
            if !self.request_service_binding(sid, b, exec_in_fg, false) {
                break;
            }
        }
    }

    /// `requestServiceBindingLocked`.
    fn request_service_binding(&mut self, sid: ServiceId, bid: BindingId, exec_in_fg: bool, rebind: bool) -> bool {
        let Some(app) = self.sr(sid).app else { return false };
        let Some(thread) = self.procs.get(&app).and_then(|p| p.thread) else { return false };
        let (requested, n_apps, intent) = {
            let b = self.bindings.get(&bid).unwrap();
            (b.requested, b.apps.len(), b.intent.clone())
        };
        if (!requested || rebind) && n_apps > 0 {
            self.bump_service_executing(sid, exec_in_fg);
            let seq = self.bind_seq_counter;
            self.bind_seq_counter += 1;
            let process_state = self.pr(app).state.set_proc_state;
            self.emit(Effect::ScheduleBindService {
                thread,
                service: sid,
                binding: bid,
                intent,
                rebind,
                process_state,
                bind_seq: seq,
            });
            let b = self.bindings.get_mut(&bid).unwrap();
            if !rebind {
                b.requested = true;
            }
            b.has_bound = true;
            b.do_rebind = false;
        }
        true
    }

    /// `sendServiceArgsLocked`.
    fn send_service_args(&mut self, sid: ServiceId, exec_in_fg: bool) {
        let n = self.sr(sid).pending_starts.len();
        if n == 0 {
            return;
        }
        let Some(app) = self.sr(sid).app else { return };
        let Some(thread) = self.procs.get(&app).and_then(|p| p.thread) else { return };
        let mut args = Vec::new();
        let now = self.now;
        while !self.sr(sid).pending_starts.is_empty() {
            let mut si = self.srm(sid).pending_starts.remove(0);
            if si.intent.is_none() && n > 1 {
                continue;
            }
            si.delivered_time = now;
            si.delivery_count += 1;
            self.bump_service_executing(sid, exec_in_fg);
            {
                let s = self.sr(sid);
                if s.fg_required && !s.fg_waiting {
                    if !s.is_foreground {
                        self.schedule_service_foreground_transition_timeout(sid);
                    } else {
                        self.srm(sid).fg_required = false;
                    }
                }
            }
            let mut flags = 0;
            if si.delivery_count > 1 {
                flags |= START_FLAG_RETRY;
            }
            if si.done_executing_count > 0 {
                flags |= START_FLAG_REDELIVERY;
            }
            args.push(ServiceStartArg {
                start_id: si.id,
                flags,
                intent: si.intent.clone(),
                task_removed: si.task_removed,
            });
            self.srm(sid).delivered_starts.push(si);
        }
        if !args.is_empty() {
            self.emit(Effect::ScheduleServiceArgs { thread, service: sid, args });
        }
    }

    fn schedule_service_foreground_transition_timeout(&mut self, sid: ServiceId) {
        let Some(app) = self.sr(sid).app else { return };
        let ok = self
            .procs
            .get(&app)
            .map(|p| !p.services.executing_services.is_empty() && p.thread.is_some())
            .unwrap_or(false);
        if !ok {
            return;
        }
        self.srm(sid).fg_waiting = true;
        let at = self.now + self.cfg.service_start_foreground_timeout;
        self.schedule(TimerKind::ServiceFg(sid), at);
    }

    /// `serviceForegroundTimeout`: startForegroundService() was not followed by startForeground().
    pub(crate) fn on_service_foreground_timeout(&mut self, sid: ServiceId) {
        let Some(s) = self.services.get(&sid) else { return };
        if !s.fg_required || !s.fg_waiting || s.destroying {
            return;
        }
        let app = s.app;
        self.srm(sid).fg_waiting = false;
        self.stop_service_locked(sid);
        if let Some(a) = app {
            let at = self.now + self.cfg.service_start_foreground_anr_delay;
            self.schedule(TimerKind::ServiceFgAnr(a, sid), at);
        }
    }

    pub(crate) fn on_service_foreground_anr(&mut self, proc: ProcId, sid: ServiceId) {
        let Some(p) = self.procs.get(&proc) else { return };
        if !p.is_running() {
            return;
        }
        let comp = self.services.get(&sid).map(|s| s.name.clone());
        let Some(comp) = comp else { return };
        self.emit(Effect::AppNotResponding {
            proc,
            pid: p.pid,
            uid: p.uid,
            process_name: p.process_name.clone(),
            kind: AnrKind::ServiceStartForeground { service: comp },
        });
    }

    /// `bumpServiceExecutingLocked`.
    fn bump_service_executing(&mut self, sid: ServiceId, fg: bool) {
        let now = self.now;
        let nesting = self.sr(sid).execute_nesting;
        let app = self.sr(sid).app;
        if nesting == 0 {
            self.srm(sid).execute_fg = fg;
            if let Some(a) = app {
                let first = {
                    let p = self.prm(a);
                    p.services.executing_services.insert(sid);
                    p.services.exec_services_fg = fg;
                    p.services.executing_services.len() == 1
                };
                if first {
                    self.schedule_service_timeout(a);
                }
            }
        } else if let Some(a) = app {
            if fg && !self.pr(a).services.exec_services_fg {
                self.prm(a).services.exec_services_fg = true;
                self.schedule_service_timeout(a);
            }
        }
        let s = self.srm(sid);
        s.execute_fg |= fg;
        s.execute_nesting += 1;
        s.executing_start = now;
    }

    fn schedule_service_timeout(&mut self, app: ProcId) {
        let p = self.pr(app);
        if p.pid == 0 || p.thread.is_none() {
            return;
        }
        let d = if p.services.exec_services_fg { self.cfg.service_timeout } else { self.cfg.service_background_timeout };
        let at = self.now + d;
        self.schedule(TimerKind::ServiceExec(app), at);
    }

    /// `serviceTimeout(proc)`: an executing service callback has not finished.
    pub(crate) fn on_service_exec_timeout(&mut self, app: ProcId) {
        let Some(p) = self.procs.get(&app) else { return };
        if p.services.executing_services.is_empty() || p.thread.is_none() || p.killed {
            return;
        }
        let now = self.now;
        let timeout = if p.services.exec_services_fg { self.cfg.service_timeout } else { self.cfg.service_background_timeout };
        let max_time = now.saturating_sub(timeout);
        let mut timed_out: Option<ServiceId> = None;
        let mut next_time = 0;
        for &sid in p.services.executing_services.iter().rev() {
            let Some(s) = self.services.get(&sid) else { continue };
            if s.executing_start <= max_time {
                timed_out = Some(sid);
                break;
            }
            if s.executing_start > next_time {
                next_time = s.executing_start;
            }
        }
        if let Some(sid) = timed_out {
            let (comp, start) = {
                let s = self.sr(sid);
                (s.name.clone(), s.executing_start)
            };
            let (pid, uid, name) = {
                let p = self.pr(app);
                (p.pid, p.uid, p.process_name.clone())
            };
            self.emit(Effect::AppNotResponding {
                proc: app,
                pid,
                uid,
                process_name: name,
                kind: AnrKind::ServiceExec { service: comp, waited: now.saturating_sub(start) },
            });
        } else {
            let at = (next_time + timeout).max(now + 1);
            self.schedule(TimerKind::ServiceExec(app), at);
        }
    }

    // ======================================================================================
    // bind / unbind / publish
    // ======================================================================================

    /// `IActivityManager.bindService` / `bindIsolatedService`.
    pub fn bind_service(&mut self, now: Millis, req: BindServiceRequest) -> ProcResult<BindOutcome> {
        self.op(now, |m| m.bind_service_inner(req))
    }

    fn bind_service_inner(&mut self, req: BindServiceRequest) -> ProcResult<BindOutcome> {
        let Some(caller) = self.procs.get(&req.caller) else {
            return Err(ProcError::Security("Unable to find app for caller when binding service".to_string()));
        };
        let is_system_caller = caller.info.uid == SYSTEM_UID;
        let caller_fg = caller.state.set_sched_group != SCHED_GROUP_BACKGROUND;
        let caller_uid = caller.info.uid;
        let flags = req.flags;
        if flags & BIND_TREAT_LIKE_ACTIVITY != 0
            && !self.perms.check_permission(PERM_MANAGE_ACTIVITY_TASKS, req.calling_pid, req.calling_uid)
        {
            return Err(ProcError::Security("BIND_TREAT_LIKE_ACTIVITY requires MANAGE_ACTIVITY_TASKS".into()));
        }
        for (flag, name) in [
            (BIND_SCHEDULE_LIKE_TOP_APP, "BIND_SCHEDULE_LIKE_TOP_APP"),
            (BIND_ALLOW_WHITELIST_MANAGEMENT, "BIND_ALLOW_WHITELIST_MANAGEMENT"),
            (BIND_ALLOW_INSTANT, "BIND_ALLOW_INSTANT"),
            (BIND_ALMOST_PERCEPTIBLE, "BIND_ALMOST_PERCEPTIBLE"),
            (BIND_ALLOW_FREEZE, "BIND_ALLOW_FREEZE"),
            (BIND_SIMULATE_ALLOW_FREEZE, "BIND_SIMULATE_ALLOW_FREEZE"),
        ] {
            if flags & flag != 0 && !is_system_caller {
                return Err(ProcError::Security(format!("Non-system caller set {} when binding service", name)));
            }
        }
        if flags & BIND_ALLOW_BACKGROUND_ACTIVITY_STARTS != 0
            && !self.perms.check_permission(PERM_START_ACTIVITIES_FROM_BG, req.calling_pid, req.calling_uid)
        {
            return Err(ProcError::Security("BIND_ALLOW_BACKGROUND_ACTIVITY_STARTS requires START_ACTIVITIES_FROM_BACKGROUND".into()));
        }
        if flags & BIND_ALLOW_FOREGROUND_SERVICE_STARTS_FROM_BACKGROUND != 0
            && !self.perms.check_permission(PERM_START_FGS_FROM_BG, req.calling_pid, req.calling_uid)
        {
            return Err(ProcError::Security("BIND_ALLOW_FOREGROUND_SERVICE_STARTS_FROM_BACKGROUND requires START_FOREGROUND_SERVICES_FROM_BACKGROUND".into()));
        }

        let sid = match self.retrieve_service(&req.intent, req.instance_name.as_deref(), req.user, req.calling_uid, req.calling_pid, true) {
            Lookup::Found(s) => s,
            Lookup::NotFound => return Ok(BindOutcome::NotFound),
            Lookup::Denied(_) => return Ok(BindOutcome::PermissionDenied),
        };
        self.srm(sid).from_background_hint = req.from_background;
        if self.pr(req.caller).services.connections.len() >= self.cfg.max_service_connections_per_process {
            self.gc_service(sid);
            return Ok(BindOutcome::NotFound);
        }
        let now = self.now;
        self.unschedule_service_restart(sid, caller_uid, false);
        if flags & BIND_AUTO_CREATE != 0 {
            self.srm(sid).last_activity = now;
        }

        // retrieveAppBindingLocked
        let key = req.intent.key.clone();
        let bid = match self.sr(sid).bindings.get(&key).copied() {
            Some(b) => b,
            None => {
                let b = BindingId(self.next_binding);
                self.next_binding += 1;
                self.bindings.insert(
                    b,
                    IntentBindRecord {
                        id: b,
                        service: sid,
                        intent: req.intent.clone(),
                        apps: Default::default(),
                        binder: None,
                        requested: false,
                        received: false,
                        has_bound: false,
                        do_rebind: false,
                    },
                );
                self.srm(sid).bindings.insert(key, b);
                b
            }
        };
        self.bindings
            .get_mut(&bid)
            .unwrap()
            .apps
            .entry(req.caller)
            .or_insert_with(|| AppBindRecord { client: req.caller, connections: Default::default() });

        let cid = ConnId(self.next_conn);
        self.next_conn += 1;
        let (client_name, client_pkg) = {
            let c = self.pr(req.caller);
            (c.process_name.clone(), c.info.package_name.clone())
        };
        let _ = client_pkg;
        self.conns.insert(
            cid,
            ConnectionRecord {
                id: cid,
                binding: bid,
                service: sid,
                client: req.caller,
                conn: req.connection,
                flags,
                client_uid: caller_uid,
                client_process_name: client_name,
                client_package: req.calling_package.clone(),
                service_dead: false,
                activity_visible: req.activity_visible,
            },
        );
        self.srm(sid).connections.entry(req.connection).or_default().push(cid);
        self.bindings.get_mut(&bid).unwrap().apps.get_mut(&req.caller).unwrap().connections.insert(cid);
        self.prm(req.caller).services.connections.insert(cid);
        self.conns_by_handle.entry(req.connection).or_default().push(cid);

        if flags & BIND_AUTO_CREATE != 0 {
            self.srm(sid).last_activity = now;
            if self.bring_up_service(sid, caller_fg, false).is_err() {
                return Ok(BindOutcome::NotFound);
            }
        }

        // setFgsRestrictionLocked(isBindService = true)
        if self.sr(sid).fgs_allow_start == FgsAllowReason::Denied {
            let allow = self.compute_fgs_allow(Some(req.caller), req.calling_uid, req.calling_pid, &req.calling_package, true);
            if allow != FgsAllowReason::Denied {
                self.srm(sid).fgs_allow_start = FgsAllowReason::BoundByAllowedClient;
            }
        }

        if let Some(app) = self.sr(sid).app {
            if flags & BIND_TREAT_LIKE_ACTIVITY != 0 {
                self.prm(app).services.treat_like_activity = true;
            }
            self.touch_lru(app);
            self.unfreeze_temporarily_inner(app, UnfreezeReason::BindService);
        }

        let (received, binder, n_apps, do_rebind, requested) = {
            let b = self.bindings.get(&bid).unwrap();
            (b.received, b.binder, b.apps.len(), b.do_rebind, b.requested)
        };
        if self.sr(sid).app.is_some() && received {
            let comp = self.sr(sid).name.clone();
            self.emit(Effect::ServiceConnected { conn: req.connection, component: comp, binder, dead: false });
            if n_apps == 1 && do_rebind {
                self.request_service_binding(sid, bid, caller_fg, true);
            }
        } else if !requested {
            self.request_service_binding(sid, bid, caller_fg, false);
        }
        Ok(BindOutcome::Bound)
    }

    /// `IActivityManager.unbindService(IServiceConnection)`. Returns false if the connection is
    /// unknown (already unbound).
    pub fn unbind_service(&mut self, now: Millis, connection: ConnHandle) -> bool {
        self.op(now, |m| {
            let Some(list) = m.conns_by_handle.get(&connection).cloned() else {
                return false;
            };
            for cid in list {
                if m.conns.contains_key(&cid) {
                    m.remove_connection(cid, None);
                }
            }
            true
        })
    }

    /// `removeConnectionLocked`: drop one connection record.
    pub(crate) fn remove_connection(&mut self, cid: ConnId, skip_app: Option<ProcId>) {
        let Some(c) = self.conns.remove(&cid) else { return };
        let sid = c.service;
        let bid = c.binding;
        // service side
        if let Some(s) = self.services.get_mut(&sid) {
            if let Some(list) = s.connections.get_mut(&c.conn) {
                list.retain(|x| *x != cid);
                if list.is_empty() {
                    s.connections.remove(&c.conn);
                }
            }
        }
        // binding / app binding
        let mut b_apps_empty = false;
        if let Some(b) = self.bindings.get_mut(&bid) {
            if let Some(ab) = b.apps.get_mut(&c.client) {
                ab.connections.remove(&cid);
                if ab.connections.is_empty() {
                    b.apps.remove(&c.client);
                }
            }
            b_apps_empty = b.apps.is_empty();
        }
        // client side
        if skip_app != Some(c.client) {
            if let Some(p) = self.procs.get_mut(&c.client) {
                p.services.connections.remove(&cid);
            }
        }
        if let Some(list) = self.conns_by_handle.get_mut(&c.conn) {
            list.retain(|x| *x != cid);
            if list.is_empty() {
                self.conns_by_handle.remove(&c.conn);
            }
        }
        if !c.service_dead {
            let (s_app, has_bound) = {
                let s = self.services.get(&sid);
                (s.and_then(|s| s.app), self.bindings.get(&bid).map(|b| b.has_bound).unwrap_or(false))
            };
            if let Some(app) = s_app {
                let thread = self.procs.get(&app).and_then(|p| p.thread);
                if let (Some(thread), true, true) = (thread, b_apps_empty, has_bound) {
                    self.bump_service_executing(sid, false);
                    if let Some(b) = self.bindings.get_mut(&bid) {
                        b.has_bound = false;
                        b.do_rebind = false;
                    }
                    let intent = self.bindings.get(&bid).unwrap().intent.clone();
                    self.emit(Effect::ScheduleUnbindService { thread, service: sid, binding: bid, intent });
                }
            }
            if let Some(s) = self.services.get(&sid) {
                if s.connections.is_empty() && !s.start_requested {
                    self.pending_services.retain(|x| *x != sid);
                }
            }
            if c.has_flag(BIND_AUTO_CREATE) {
                let has_auto = self.has_auto_create_connections(sid);
                self.bring_down_service_if_needed(sid, true, has_auto);
            }
        }
        self.gc_service(sid);
    }

    pub(crate) fn has_auto_create_connections(&self, sid: ServiceId) -> bool {
        self.services
            .get(&sid)
            .map(|s| {
                s.connections
                    .values()
                    .flatten()
                    .filter_map(|c| self.conns.get(c))
                    .any(|c| c.has_flag(BIND_AUTO_CREATE))
            })
            .unwrap_or(false)
    }

    /// `IActivityManager.publishService(token, bindToken, binder)`: `onBind` returned.
    pub fn publish_service(
        &mut self,
        now: Millis,
        service: ServiceId,
        binding: BindingId,
        binder: Option<BinderHandle>,
    ) -> ProcResult<()> {
        self.op(now, |m| {
            if !m.services.contains_key(&service) {
                return Err(ProcError::IllegalArgument("Invalid service token".into()));
            }
            let Some(b) = m.bindings.get_mut(&binding) else {
                return Err(ProcError::IllegalArgument("Invalid intent bind record".into()));
            };
            if !b.received {
                b.binder = binder;
                b.requested = true;
                b.received = true;
                let key = b.intent.key.clone();
                let comp = m.sr(service).name.clone();
                let conns: Vec<ConnId> = m.sr(service).connections.values().flatten().copied().collect();
                for cid in conns.into_iter().rev() {
                    let Some(c) = m.conns.get(&cid) else { continue };
                    let Some(cb) = m.bindings.get(&c.binding) else { continue };
                    if cb.intent.key != key {
                        continue;
                    }
                    let conn = c.conn;
                    m.emit(Effect::ServiceConnected { conn, component: comp.clone(), binder, dead: false });
                }
            }
            let in_destroying = m.destroying_services.contains(&service);
            m.service_done_executing_inner(service, in_destroying, false);
            Ok(())
        })
    }

    /// `IActivityManager.unbindFinished(token, bindToken)`: `onUnbind` returned true (wants `onRebind`).
    pub fn unbind_finished(&mut self, now: Millis, service: ServiceId, binding: BindingId) -> ProcResult<()> {
        self.op(now, |m| {
            if !m.services.contains_key(&service) {
                return Err(ProcError::IllegalArgument("Invalid service token".into()));
            }
            if !m.bindings.contains_key(&binding) {
                return Err(ProcError::IllegalArgument("Invalid intent bind record".into()));
            }
            let in_destroying = m.destroying_services.contains(&service);
            let n_apps = m.bindings.get(&binding).unwrap().apps.len();
            if n_apps > 0 && !in_destroying {
                let in_fg = m
                    .bindings
                    .get(&binding)
                    .unwrap()
                    .apps
                    .keys()
                    .any(|c| m.procs.get(c).map(|p| p.state.set_sched_group != SCHED_GROUP_BACKGROUND).unwrap_or(false));
                m.request_service_binding(service, binding, in_fg, true);
            } else if let Some(b) = m.bindings.get_mut(&binding) {
                b.do_rebind = true;
            }
            m.service_done_executing_inner(service, in_destroying, false);
            Ok(())
        })
    }

    // ======================================================================================
    // serviceDoneExecuting
    // ======================================================================================

    /// `IActivityManager.serviceDoneExecuting(token, type, startId, res)`.
    pub fn service_done_executing(
        &mut self,
        now: Millis,
        service: ServiceId,
        kind: i32,
        start_id: i32,
        res: i32,
    ) -> ProcResult<()> {
        self.op(now, |m| {
            if !m.services.contains_key(&service) {
                return Err(ProcError::IllegalArgument("Invalid service token".into()));
            }
            let in_destroying = m.destroying_services.contains(&service);
            if kind == SERVICE_DONE_EXECUTING_START {
                m.srm(service).call_start = true;
                if res != START_TASK_REMOVED_COMPLETE {
                    m.srm(service).start_command_result = res;
                }
                match res {
                    START_STICKY_COMPATIBILITY | START_STICKY => {
                        m.find_delivered_start(service, start_id, false, true);
                        m.srm(service).stop_if_killed = false;
                    }
                    START_NOT_STICKY => {
                        m.find_delivered_start(service, start_id, false, true);
                        if m.sr(service).last_start_id == start_id {
                            m.srm(service).stop_if_killed = true;
                        }
                    }
                    START_REDELIVER_INTENT => {
                        let s = m.srm(service);
                        if let Some(si) = s.delivered_starts.iter_mut().find(|i| i.id == start_id && !i.task_removed) {
                            si.delivery_count = 0;
                            si.done_executing_count += 1;
                            s.stop_if_killed = true;
                        }
                    }
                    START_TASK_REMOVED_COMPLETE => {
                        m.find_delivered_start(service, start_id, true, true);
                    }
                    _ => {
                        return Err(ProcError::IllegalArgument(format!("Unknown service start result: {}", res)));
                    }
                }
                if res == START_STICKY_COMPATIBILITY {
                    m.srm(service).call_start = false;
                }
            } else if kind == SERVICE_DONE_EXECUTING_STOP {
                if in_destroying && m.sr(service).execute_nesting != 1 {
                    // fake it to keep from ANR due to orphaned entry
                    m.srm(service).execute_nesting = 1;
                }
            }
            m.service_done_executing_inner(service, in_destroying, in_destroying);
            Ok(())
        })
    }

    fn find_delivered_start(&mut self, sid: ServiceId, id: i32, task_removed: bool, remove: bool) -> Option<StartItem> {
        let s = self.srm(sid);
        let pos = s.delivered_starts.iter().position(|i| i.id == id && i.task_removed == task_removed)?;
        if remove { Some(s.delivered_starts.remove(pos)) } else { Some(s.delivered_starts[pos].clone()) }
    }

    /// `serviceDoneExecutingLocked(r, inDestroying, finishing, ...)`.
    fn service_done_executing_inner(&mut self, sid: ServiceId, in_destroying: bool, finishing: bool) {
        let Some(s) = self.services.get_mut(&sid) else { return };
        s.execute_nesting = (s.execute_nesting - 1).max(0);
        if s.execute_nesting > 0 {
            return;
        }
        let app = s.app;
        let execute_fg = s.execute_fg;
        if let Some(a) = app {
            if let Some(p) = self.procs.get_mut(&a) {
                p.services.exec_services_fg = false;
                p.services.executing_services.remove(&sid);
                if p.services.executing_services.is_empty() {
                    self.cancel(&TimerKind::ServiceExec(a));
                } else if execute_fg {
                    let any_fg = self
                        .procs
                        .get(&a)
                        .unwrap()
                        .services
                        .executing_services
                        .iter()
                        .filter_map(|x| self.services.get(x))
                        .any(|x| x.execute_fg);
                    if any_fg {
                        self.prm(a).services.exec_services_fg = true;
                    }
                }
            }
            if in_destroying {
                self.destroying_services.retain(|x| *x != sid);
                // r.bindings.clear(): the binding states are dead; the records stay reachable for
                // connections that outlive the service (they are dropped with the service record).
                let bs: Vec<BindingId> = self.sr(sid).bindings.values().copied().collect();
                for b in bs {
                    if let Some(br) = self.bindings.get_mut(&b) {
                        br.binder = None;
                        br.requested = false;
                        br.received = false;
                        br.has_bound = false;
                    }
                }
            }
        }
        let s = self.srm(sid);
        s.execute_fg = false;
        if finishing {
            let persistent = app.map(|a| self.procs.get(&a).map(|p| p.persistent).unwrap_or(false)).unwrap_or(false);
            if let Some(a) = app {
                if !persistent {
                    if let Some(p) = self.procs.get_mut(&a) {
                        p.services.running_services.remove(&sid);
                    }
                }
            }
            let s = self.srm(sid);
            s.app = None;
            s.isolation_host_proc = None;
            s.destroying = false;
        }
        self.gc_service(sid);
    }

    // ======================================================================================
    // bring down
    // ======================================================================================

    fn bring_down_service_if_needed(&mut self, sid: ServiceId, know_conn: bool, has_conn: bool) {
        if self.is_service_needed(sid, know_conn, has_conn) {
            return;
        }
        if self.pending_services.contains(&sid) {
            return;
        }
        self.bring_down_service(sid);
    }

    /// `isServiceNeededLocked`.
    pub(crate) fn is_service_needed(&self, sid: ServiceId, know_conn: bool, has_conn: bool) -> bool {
        let Some(s) = self.services.get(&sid) else { return false };
        if s.start_requested {
            return true;
        }
        let has = if know_conn { has_conn } else { self.has_auto_create_connections(sid) };
        has
    }

    /// `bringDownServiceLocked`.
    pub(crate) fn bring_down_service(&mut self, sid: ServiceId) {
        if !self.services.contains_key(&sid) {
            return;
        }
        // Tell clients the service is gone.
        let comp = self.sr(sid).name.clone();
        let conns: Vec<ConnId> = self.sr(sid).connections.values().flatten().copied().collect();
        for cid in conns {
            if let Some(c) = self.conns.get_mut(&cid) {
                c.service_dead = true;
                let conn = c.conn;
                self.emit(Effect::ServiceConnected { conn, component: comp.clone(), binder: None, dead: true });
            }
        }
        let app = self.sr(sid).app;
        let thread = app.and_then(|a| self.procs.get(&a)).and_then(|p| if p.thread_ready() { p.thread } else { None });
        if thread.is_some() {
            let bs: Vec<BindingId> = self.sr(sid).bindings.values().copied().collect();
            for b in bs.into_iter().rev() {
                let (has_bound, intent) = {
                    let br = self.bindings.get(&b).unwrap();
                    (br.has_bound, br.intent.clone())
                };
                if has_bound {
                    self.bump_service_executing(sid, false);
                    let br = self.bindings.get_mut(&b).unwrap();
                    br.has_bound = false;
                    br.requested = false;
                    self.emit(Effect::ScheduleUnbindService { thread: thread.unwrap(), service: sid, binding: b, intent });
                }
            }
        }
        if self.sr(sid).fg_required {
            let s = self.srm(sid);
            s.fg_required = false;
            s.fg_waiting = false;
            self.cancel(&TimerKind::ServiceFg(sid));
            if let Some(a) = app {
                if let Some(th) = self.procs.get(&a).and_then(|p| p.thread) {
                    let msg = format!(
                        "Context.startForegroundService() did not then call Service.startForeground(): ServiceRecord{{{}}}",
                        comp.flatten_short()
                    );
                    self.emit(Effect::ScheduleCrash {
                        thread: th,
                        message: msg,
                        type_id: CRASH_TYPE_FOREGROUND_SERVICE_DID_NOT_START_IN_TIME,
                        component: Some(comp.clone()),
                    });
                }
            }
        }
        let now = self.now;
        {
            let s = self.srm(sid);
            s.destroy_time = now;
        }
        // remove from the name map: a later start creates a fresh record
        {
            let key = (self.sr(sid).user_id, comp.clone());
            if self.services_by_name.get(&key) == Some(&sid) {
                self.services_by_name.remove(&key);
            }
        }
        self.unschedule_service_restart(sid, 0, true);
        self.pending_services.retain(|x| *x != sid);

        self.cancel_foreground_notification(sid);
        let exiting_fg = self.sr(sid).is_foreground;
        {
            let s = self.srm(sid);
            s.is_foreground = false;
            s.foreground_id = 0;
            s.foreground_notification = None;
            s.foreground_service_type = 0;
            s.short_fgs_start = None;
            s.pending_starts.clear();
            s.delivered_starts.clear();
            s.start_requested = false;
        }
        let _ = exiting_fg;

        if let Some(a) = app {
            // stopServiceAndUpdateAllowlistManagerLocked: the host no longer counts it as running
            let persistent = self.procs.get(&a).map(|p| p.persistent).unwrap_or(false);
            if !persistent {
                if let Some(p) = self.procs.get_mut(&a) {
                    p.services.running_services.remove(&sid);
                }
            }
            if let Some(th) = thread {
                self.touch_lru(a);
                self.update_service_foreground(a);
                self.bump_service_executing(sid, false);
                self.destroying_services.push(sid);
                self.srm(sid).destroying = true;
                self.emit(Effect::ScheduleStopService { thread: th, service: sid });
            } else {
                // no live app to run onDestroy
                self.srm(sid).app = None;
            }
        }
        self.gc_service(sid);
    }

    // ======================================================================================
    // process death and process start events
    // ======================================================================================

    /// `ActiveServices.killServicesLocked`.
    pub(crate) fn kill_services(&mut self, app: ProcId, allow_restart: bool) {
        // Clean up the connections this application has to other services.
        let conns: Vec<ConnId> = self.pr(app).services.connections.iter().copied().collect();
        for cid in conns {
            self.remove_connection(cid, Some(app));
        }
        self.prm(app).services.connections.clear();

        let running: Vec<ServiceId> = self.pr(app).services.running_services.iter().copied().collect();
        let persistent = self.pr(app).persistent;
        // Clear app state from services.
        for &sid in &running {
            let Some(s) = self.services.get_mut(&sid) else { continue };
            s.app = None;
            s.isolation_host_proc = None;
            s.execute_nesting = 0;
            s.destroying = false;
            self.destroying_services.retain(|x| *x != sid);
            let bs: Vec<BindingId> = self.sr(sid).bindings.values().copied().collect();
            for b in bs {
                if let Some(br) = self.bindings.get_mut(&b) {
                    br.binder = None;
                    br.requested = false;
                    br.received = false;
                    br.has_bound = false;
                }
            }
        }

        let user_running = self.perms.is_user_running(self.pr(app).user_id);
        for &sid in &running {
            if !persistent {
                self.prm(app).services.running_services.remove(&sid);
            }
            let Some(s) = self.services.get(&sid) else { continue };
            let cur = self.services_by_name.get(&(s.user_id, s.name.clone())).copied();
            if cur != Some(sid) {
                self.gc_service(sid);
                continue;
            }
            let crash_count = s.crash_count;
            let svc_persistent = s.info.app.is_persistent();
            if allow_restart && crash_count >= self.cfg.bound_service_max_crash_retry && !svc_persistent {
                self.bring_down_service(sid);
            } else if !allow_restart || !user_running {
                self.bring_down_service(sid);
            } else {
                let scheduled = self.schedule_service_restart(sid, true);
                if !scheduled {
                    self.bring_down_service(sid);
                } else if self.sr(sid).can_stop_if_killed(false) {
                    self.srm(sid).start_requested = false;
                }
            }
        }

        if !allow_restart {
            self.prm(app).services.running_services.clear();
            let (name, uid) = {
                let p = self.pr(app);
                (p.process_name.clone(), p.info.uid)
            };
            let matches = |m: &Self, s: &ServiceId| {
                m.services.get(s).map(|r| r.process_name == name && r.info.app.uid == uid).unwrap_or(false)
            };
            let restarting: Vec<ServiceId> = self.restarting_services.iter().copied().filter(|s| matches(self, s)).collect();
            for s in restarting {
                self.restarting_services.retain(|x| *x != s);
                self.cancel(&TimerKind::ServiceRestart(s));
                self.gc_service(s);
            }
            let pending: Vec<ServiceId> = self.pending_services.iter().copied().filter(|s| matches(self, s)).collect();
            for s in pending {
                self.pending_services.retain(|x| *x != s);
                self.gc_service(s);
            }
        }
        // destroying list entries owned by this app
        let d: Vec<ServiceId> = self.destroying_services.iter().copied().filter(|s| self.services.get(s).map(|x| x.app == Some(app)).unwrap_or(false)).collect();
        for s in d {
            self.destroying_services.retain(|x| *x != s);
            if let Some(r) = self.services.get_mut(&s) {
                r.app = None;
                r.destroying = false;
                r.execute_nesting = 0;
            }
            self.gc_service(s);
        }
        {
            let p = self.prm(app);
            p.services.executing_services.clear();
            p.services.exec_services_fg = false;
        }
        self.cancel(&TimerKind::ServiceExec(app));
        self.update_service_foreground(app);
    }

    /// `processStartTimedOutLocked`: pending services of a process that never came up are brought down.
    pub(crate) fn process_start_timed_out_services(&mut self, proc: ProcId) {
        let (uid, name) = {
            let p = self.pr(proc);
            (p.info.uid, p.process_name.clone())
        };
        let victims: Vec<ServiceId> = self
            .pending_services
            .iter()
            .copied()
            .filter(|s| {
                self.services
                    .get(s)
                    .map(|r| (r.info.app.uid == uid && r.process_name == name) || r.isolation_host_proc == Some(proc))
                    .unwrap_or(false)
            })
            .collect();
        for s in victims {
            self.srm(s).isolation_host_proc = None;
            self.pending_services.retain(|x| *x != s);
            self.bring_down_service(s);
        }
    }

    /// `ActiveServices.attachApplicationLocked`: the process finished attaching.
    pub(crate) fn attach_application_services(&mut self, app: ProcId) {
        let (uid, name) = {
            let p = self.pr(app);
            (p.info.uid, p.process_name.clone())
        };
        let pend: Vec<ServiceId> = self
            .pending_services
            .iter()
            .copied()
            .filter(|s| {
                self.services
                    .get(s)
                    .map(|r| r.isolation_host_proc == Some(app) || (r.info.app.uid == uid && r.process_name == name))
                    .unwrap_or(false)
            })
            .collect();
        for sid in pend {
            self.pending_services.retain(|x| *x != sid);
            let fg = self.sr(sid).created_from_fg;
            let pkg = self.sr(sid).info.app.package_name.clone();
            self.prm(app).packages.insert(pkg);
            self.real_start_service(sid, app, fg);
            if !self.is_service_needed(sid, false, false) {
                self.bring_down_service(sid);
            }
        }
        // Services waiting to restart in this process: now is a good time.
        let restarting: Vec<ServiceId> = self
            .restarting_services
            .iter()
            .copied()
            .filter(|s| {
                self.services
                    .get(s)
                    .map(|r| r.isolation_host_proc == Some(app) || (r.info.app.uid == uid && r.process_name == name))
                    .unwrap_or(false)
            })
            .collect();
        for sid in restarting {
            self.cancel(&TimerKind::ServiceRestart(sid));
            self.perform_service_restart(sid);
        }
    }

    // ======================================================================================
    // restart policy
    // ======================================================================================

    /// `scheduleServiceRestartLocked`: returns whether a restart was scheduled.
    pub(crate) fn schedule_service_restart(&mut self, sid: ServiceId, allow_cancel: bool) -> bool {
        let now = self.now;
        let persistent_app = self.sr(sid).info.app.is_persistent();
        let old_pos = self.restarting_services.iter().position(|&s| s == sid);
        let mut in_restarting = old_pos.is_some();
        let reason: &str;
        if !persistent_app {
            let mut min_duration = self.cfg.service_restart_duration;
            let mut reset_time = self.cfg.service_reset_run_duration;
            let mut canceled = false;
            // Delivered but unfinished starts go back to the pending list.
            let mut delivered = std::mem::take(&mut self.srm(sid).delivered_starts);
            for si in delivered.drain(..).rev() {
                if si.intent.is_none() {
                    // regenerated if needed
                } else if !allow_cancel
                    || (si.delivery_count < MAX_DELIVERY_COUNT && si.done_executing_count < MAX_DONE_EXECUTING_COUNT)
                {
                    let dur = (now.saturating_sub(si.delivered_time)) * 2;
                    if min_duration < dur {
                        min_duration = dur;
                    }
                    if reset_time < dur {
                        reset_time = dur;
                    }
                    self.srm(sid).pending_starts.insert(0, si);
                } else {
                    canceled = true;
                }
            }
            if allow_cancel {
                let should_stop = self.sr(sid).can_stop_if_killed(canceled);
                if should_stop && !self.has_auto_create_connections(sid) {
                    return false;
                }
                reason = if self.sr(sid).start_requested && !should_stop { "start-requested" } else { "connection" };
            } else {
                reason = "always";
            }
            let _ = reason;
            let factor = self.cfg.service_restart_duration_factor;
            let crash_dur = self.cfg.bound_service_crash_restart_duration;
            {
                let s = self.srm(sid);
                s.total_restart_count += 1;
                if s.restart_delay == 0 {
                    s.restart_count += 1;
                    s.restart_delay = min_duration;
                } else if s.crash_count > 1 {
                    s.restart_delay = crash_dur.saturating_mul(s.crash_count as u64 - 1).min(MAX_RESTART_DELAY);
                } else if now > s.restart_time + reset_time {
                    s.restart_count = 1;
                    s.restart_delay = min_duration;
                } else {
                    s.restart_delay = s.restart_delay.saturating_mul(factor).min(MAX_RESTART_DELAY); // Java longs wrap; a restart loop overflowed a u64 here
                    if s.restart_delay < min_duration {
                        s.restart_delay = min_duration;
                    }
                }
                s.next_restart_time = now.saturating_add(s.restart_delay);
            }
            // Backoff is enabled: keep restarts of different services apart.
            if in_restarting {
                if let Some(pos) = old_pos {
                    self.restarting_services.remove(pos);
                }
                in_restarting = false;
            }
            let extra = 0u64; // getExtraRestartTimeInBetweenLocked (memory-pressure extra delay: normal => 0)
            if self.restarting_services.is_empty() {
                let s = self.srm(sid);
                s.next_restart_time = s.next_restart_time.max(now + extra);
                s.restart_delay = s.next_restart_time - now;
            } else {
                let between = extra + self.cfg.service_min_restart_time_between;
                loop {
                    let mut repeat = false;
                    let next = self.sr(sid).next_restart_time;
                    for i in (0..self.restarting_services.len()).rev() {
                        let r2 = self.restarting_services[i];
                        let n2 = self.sr(r2).next_restart_time;
                        if next + between >= n2 && next < n2 + between {
                            let s = self.srm(sid);
                            s.next_restart_time = n2 + between;
                            s.restart_delay = s.next_restart_time - now;
                            repeat = true;
                            break;
                        } else if next >= n2 + between {
                            break;
                        }
                    }
                    if !repeat {
                        break;
                    }
                }
            }
        } else {
            // Persistent processes are restarted immediately.
            let s = self.srm(sid);
            s.total_restart_count += 1;
            s.restart_count = 0;
            s.restart_delay = 0;
            s.next_restart_time = now;
        }

        if !in_restarting {
            self.srm(sid).created_from_fg = false;
            let next = self.sr(sid).next_restart_time;
            let mut added = false;
            for i in 0..self.restarting_services.len() {
                let r2 = self.restarting_services[i];
                if self.sr(r2).next_restart_time > next {
                    self.restarting_services.insert(i, sid);
                    added = true;
                    break;
                }
            }
            if !added {
                self.restarting_services.push(sid);
            }
        }
        self.cancel_foreground_notification(sid);
        // performScheduleRestartLocked
        if self.sr(sid).fg_required && self.sr(sid).fg_waiting {
            self.cancel(&TimerKind::ServiceFg(sid));
            self.srm(sid).fg_waiting = false;
        }
        let at = self.sr(sid).next_restart_time;
        self.schedule(TimerKind::ServiceRestart(sid), at);
        true
    }

    /// `unscheduleServiceRestartLocked`.
    pub(crate) fn unschedule_service_restart(&mut self, sid: ServiceId, calling_uid: Uid, force: bool) -> bool {
        let s = self.sr(sid);
        if !force && s.restart_delay == 0 {
            return false;
        }
        let app_uid = s.info.app.uid;
        let removed = self.restarting_services.iter().position(|&x| x == sid).map(|p| {
            self.restarting_services.remove(p);
        });
        if removed.is_some() || calling_uid != app_uid {
            self.srm(sid).reset_restart_counter();
        }
        self.cancel(&TimerKind::ServiceRestart(sid));
        true
    }

    /// `performServiceRestartLocked` (the restarter fired).
    pub(crate) fn perform_service_restart(&mut self, sid: ServiceId) {
        if !self.restarting_services.contains(&sid) {
            return;
        }
        if !self.is_service_needed(sid, false, false) {
            return;
        }
        let fg = self.sr(sid).created_from_fg;
        let _ = self.bring_up_service(sid, fg, true);
    }

    /// `stopInBackgroundLocked(uid)`: a uid went idle; stop its started services that the
    /// background check would not let it start now.
    pub(crate) fn stop_in_background(&mut self, uid: Uid) -> bool {
        let victims: Vec<ServiceId> = self
            .services
            .values()
            .filter(|s| s.info.app.uid == uid && s.start_requested)
            .filter(|s| {
                self.app_start_mode(uid, &s.info.app.package_name, s.info.app.target_sdk_version, -1, false, false, false)
                    != APP_START_MODE_NORMAL
            })
            .map(|s| s.id)
            .collect();
        let any = !victims.is_empty();
        for v in victims {
            if self.services.contains_key(&v) {
                self.stop_service_locked(v);
            }
        }
        any
    }

    // ======================================================================================
    // foreground services
    // ======================================================================================

    /// `IActivityManager.setServiceForeground(className, token, id, notification, flags, type)`.
    /// `id == 0` is `stopForeground`.
    pub fn set_service_foreground(
        &mut self,
        now: Millis,
        service: ServiceId,
        id: i32,
        notification: Option<NotificationRef>,
        flags: i32,
        fgs_type: i32,
    ) -> ProcResult<()> {
        self.op(now, |m| m.set_service_foreground_inner(service, id, notification, flags, fgs_type))
    }

    fn set_service_foreground_inner(
        &mut self,
        sid: ServiceId,
        id: i32,
        notification: Option<NotificationRef>,
        flags: i32,
        mut fgs_type: i32,
    ) -> ProcResult<()> {
        let Some(s) = self.services.get(&sid) else { return Ok(()) };
        let Some(app) = s.app else {
            return Err(ProcError::IllegalState("startForeground() on a service that is not running".into()));
        };
        let (target_sdk, app_uid, app_pid) = {
            let a = self.pr(app);
            (s.info.app.target_sdk_version, a.info.uid, a.pid)
        };
        if id != 0 {
            let Some(notification) = notification else {
                return Err(ProcError::IllegalArgument("null notification".into()));
            };
            if target_sdk >= SDK_P
                && !self.perms.check_permission(PERM_FOREGROUND_SERVICE, app_pid, app_uid)
            {
                return Err(ProcError::Security(format!(
                    "Permission Denial: startForeground from pid={}, uid={} requires {}",
                    app_pid, app_uid, PERM_FOREGROUND_SERVICE
                )));
            }
            let manifest_type = s.info.foreground_service_type;
            let start_type = fgs_type;
            if fgs_type == FOREGROUND_SERVICE_TYPE_MANIFEST {
                fgs_type = manifest_type;
            }
            if fgs_type & manifest_type != fgs_type {
                return Err(ProcError::IllegalArgument(format!(
                    "foregroundServiceType 0x{:08X} is not a subset of foregroundServiceType attribute 0x{:08X} in service element of manifest file",
                    fgs_type as u32, manifest_type as u32
                )));
            }
            if fgs_type & FOREGROUND_SERVICE_TYPE_SHORT_SERVICE != 0 && fgs_type != FOREGROUND_SERVICE_TYPE_SHORT_SERVICE {
                fgs_type &= !FOREGROUND_SERVICE_TYPE_SHORT_SERVICE;
            }
            let orig_fg_required = self.sr(sid).fg_required;
            if orig_fg_required {
                let s = self.srm(sid);
                s.fg_required = false;
                s.fg_waiting = false;
                self.cancel(&TimerKind::ServiceFg(sid));
            }
            let pkg = self.sr(sid).info.app.package_name.clone();
            let mut ignore_foreground = false;
            match self.perms.start_foreground_op_mode(app_uid, &pkg) {
                0 => {}
                1 => ignore_foreground = true,
                _ => return Err(ProcError::Security("Foreground not allowed as per app op".into())),
            }

            let restriction_enabled = self.is_bg_fgs_restriction_enabled(sid, app_uid, Some(app));
            if !ignore_foreground {
                if fgs_type == FOREGROUND_SERVICE_TYPE_SHORT_SERVICE && !self.sr(sid).start_requested {
                    return Err(ProcError::StartForegroundCalledOnStoppedService(
                        "startForeground(SHORT_SERVICE) called on a service that's not started.".into(),
                    ));
                }
                // Recompute the allowance when the situation changed since the service was started
                // (startService() then a late startForeground(), or a type change from SHORT_SERVICE).
                let now = self.now;
                let recalc = {
                    let s = self.sr(sid);
                    let delay = now.saturating_sub(s.create_time);
                    (s.is_foreground && s.is_short_fgs())
                        || (s.start_foreground_count == 0 && !orig_fg_required && delay > self.cfg.fgs_start_foreground_timeout)
                        || s.start_foreground_count >= 1
                };
                if recalc {
                    let allow = self.compute_fgs_allow(Some(app), app_uid, app_pid, &pkg, false);
                    let prev = self.sr(sid).fgs_allow_start;
                    self.srm(sid).fgs_allow_start = if prev != FgsAllowReason::Denied && self.sr(sid).start_foreground_count >= 1 {
                        prev
                    } else {
                        allow
                    };
                }
                if self.sr(sid).fgs_allow_start == FgsAllowReason::Denied && restriction_enabled {
                    // A short FGS may still be started (type change to SHORT_SERVICE bypasses BFSL).
                    let bypass = fgs_type == FOREGROUND_SERVICE_TYPE_SHORT_SERVICE && self.sr(sid).is_foreground;
                    if !bypass {
                        let msg = format!(
                            "Service.startForeground() not allowed due to mAllowStartForeground false: service {}",
                            self.sr(sid).name.flatten_short()
                        );
                        if self.fgs_start_exception_enabled(Some(app)) {
                            return Err(ProcError::ForegroundServiceStartNotAllowed(msg));
                        }
                        ignore_foreground = true;
                    }
                }
                if !ignore_foreground {
                    self.validate_foreground_service_type(sid, fgs_type, start_type, app_pid, app_uid, target_sdk)?;
                }
            }

            if !ignore_foreground {
                let now = self.now;
                let was_fg = self.sr(sid).is_foreground;
                if self.sr(sid).foreground_id != id {
                    self.cancel_foreground_notification(sid);
                    self.srm(sid).foreground_id = id;
                }
                {
                    let s = self.srm(sid);
                    s.foreground_notification = Some(notification);
                    s.foreground_service_type = fgs_type;
                    if !was_fg {
                        s.is_foreground = true;
                        s.start_foreground_count += 1;
                    }
                    s.short_fgs_start = if fgs_type == FOREGROUND_SERVICE_TYPE_SHORT_SERVICE {
                        if was_fg && s.short_fgs_start.is_some() { s.short_fgs_start } else { Some(now) }
                    } else {
                        None
                    };
                }
                self.post_foreground_notification_if_any(sid);
                self.touch_lru(app);
                self.update_service_foreground(app);
            }
        } else if self.sr(sid).is_foreground {
            let pkg = self.sr(sid).info.app.package_name.clone();
            let _ = pkg;
            if flags & STOP_FOREGROUND_REMOVE != 0 {
                self.cancel_foreground_notification(sid);
                let s = self.srm(sid);
                s.foreground_id = 0;
                s.foreground_notification = None;
            } else if target_sdk >= SDK_LOLLIPOP && flags & STOP_FOREGROUND_DETACH != 0 {
                let s = self.srm(sid);
                s.foreground_id = 0;
                s.foreground_notification = None;
            }
            let s = self.srm(sid);
            s.is_foreground = false;
            s.foreground_service_type = 0;
            s.short_fgs_start = None;
            self.update_service_foreground(app);
        }
        Ok(())
    }

    /// `validateForegroundServiceType` (`ForegroundServiceTypePolicy` at the level of error codes).
    fn validate_foreground_service_type(
        &self,
        sid: ServiceId,
        fgs_type: i32,
        start_type: i32,
        pid: Pid,
        uid: Uid,
        target_sdk: i32,
    ) -> ProcResult<()> {
        if fgs_type == FOREGROUND_SERVICE_TYPE_NONE {
            // A type is mandatory for apps targeting U+.
            if target_sdk >= SDK_U {
                if start_type == FOREGROUND_SERVICE_TYPE_MANIFEST || start_type == 0 {
                    return Err(ProcError::MissingForegroundServiceType(format!(
                        "Starting FGS without a type  callerApp={} targetSDK={}",
                        self.sr(sid).name.flatten_short(),
                        target_sdk
                    )));
                }
            }
            return Ok(());
        }
        if target_sdk < SDK_U {
            return Ok(());
        }
        let mut bits = fgs_type;
        while bits != 0 {
            let top = 1i32 << (31 - (bits as u32).leading_zeros());
            bits &= !top;
            if let Some(perm) = fgs_type_permission(top) {
                if !self.perms.check_permission(perm, pid, uid) {
                    return Err(ProcError::Security(format!(
                        "Starting FGS with type {} callerApp={} targetSDK={} requires permissions: all of the permissions allOf={} any of the permissions anyOf={{}}",
                        fgs_type_label(top),
                        self.sr(sid).name.flatten_short(),
                        target_sdk,
                        perm
                    )));
                }
            }
        }
        Ok(())
    }

    fn post_foreground_notification_if_any(&mut self, sid: ServiceId) {
        let s = self.sr(sid);
        if let (true, Some(n), id) = (s.is_foreground, s.foreground_notification, s.foreground_id) {
            if id != 0 {
                let ev = Effect::PostForegroundNotification {
                    service: sid,
                    component: s.name.clone(),
                    package: s.info.app.package_name.clone(),
                    uid: s.info.app.uid,
                    user: s.user_id,
                    id,
                    notification: n,
                    fgs_type: s.foreground_service_type,
                };
                self.emit(ev);
            }
        }
    }

    fn cancel_foreground_notification(&mut self, sid: ServiceId) {
        let s = self.sr(sid);
        if s.foreground_id != 0 {
            let ev = Effect::CancelForegroundNotification {
                package: s.info.app.package_name.clone(),
                uid: s.info.app.uid,
                user: s.user_id,
                id: s.foreground_id,
            };
            self.emit(ev);
        }
    }

    /// `updateServiceForegroundLocked`: recompute and report the process's foreground-service types.
    pub(crate) fn update_service_foreground(&mut self, app: ProcId) {
        let Some(p) = self.procs.get(&app) else { return };
        let mut any = false;
        let mut types = 0;
        for s in p.services.running_services.iter().filter_map(|s| self.services.get(s)) {
            if s.is_foreground || s.fg_required {
                any = true;
                types |= s.foreground_service_type;
            }
        }
        let new = if any { Some(types) } else { None };
        if p.services.reported_fgs_types != new {
            let (pid, uid) = (p.pid, p.uid);
            self.prm(app).services.reported_fgs_types = new;
            self.emit(Effect::ForegroundServicesChanged { pid, uid, types: types });
        }
    }

    /// `IActivityManager.getForegroundServiceType`.
    pub fn foreground_service_type(&self, service: ServiceId) -> i32 {
        self.services.get(&service).map(|s| s.foreground_service_type).unwrap_or(0)
    }

    /// `ActivityManager.peekService`: the published binder of an already bound service.
    pub fn peek_service(&mut self, intent: &IntentRef, user: UserId, calling_uid: Uid, calling_pid: Pid) -> Option<BinderHandle> {
        match self.retrieve_service(intent, None, user, calling_uid, calling_pid, false) {
            Lookup::Found(sid) => self
                .sr(sid)
                .bindings
                .get(&intent.key)
                .and_then(|b| self.bindings.get(b))
                .and_then(|b| b.binder),
            _ => None,
        }
    }

    /// Update whether the activity a connection was made from is visible (`BIND_ADJUST_WITH_ACTIVITY`).
    pub fn set_connection_activity_visible(&mut self, now: Millis, conn: ConnId, visible: bool) {
        self.op(now, |m| {
            if let Some(c) = m.conns.get_mut(&conn) {
                c.activity_visible = visible;
            }
        })
    }
}

/// `ForegroundServiceTypePolicy` required permission per type (targetSdk >= U).
fn fgs_type_permission(bit: i32) -> Option<&'static str> {
    Some(match bit {
        FOREGROUND_SERVICE_TYPE_DATA_SYNC => "android.permission.FOREGROUND_SERVICE_DATA_SYNC",
        FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK => "android.permission.FOREGROUND_SERVICE_MEDIA_PLAYBACK",
        FOREGROUND_SERVICE_TYPE_PHONE_CALL => "android.permission.FOREGROUND_SERVICE_PHONE_CALL",
        FOREGROUND_SERVICE_TYPE_LOCATION => "android.permission.FOREGROUND_SERVICE_LOCATION",
        FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE => "android.permission.FOREGROUND_SERVICE_CONNECTED_DEVICE",
        FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION => "android.permission.FOREGROUND_SERVICE_MEDIA_PROJECTION",
        FOREGROUND_SERVICE_TYPE_CAMERA => "android.permission.FOREGROUND_SERVICE_CAMERA",
        FOREGROUND_SERVICE_TYPE_MICROPHONE => "android.permission.FOREGROUND_SERVICE_MICROPHONE",
        FOREGROUND_SERVICE_TYPE_HEALTH => "android.permission.FOREGROUND_SERVICE_HEALTH",
        FOREGROUND_SERVICE_TYPE_REMOTE_MESSAGING => "android.permission.FOREGROUND_SERVICE_REMOTE_MESSAGING",
        FOREGROUND_SERVICE_TYPE_SYSTEM_EXEMPTED => "android.permission.FOREGROUND_SERVICE_SYSTEM_EXEMPTED",
        FOREGROUND_SERVICE_TYPE_FILE_MANAGEMENT => "android.permission.FOREGROUND_SERVICE_FILE_MANAGEMENT",
        FOREGROUND_SERVICE_TYPE_MEDIA_PROCESSING => "android.permission.FOREGROUND_SERVICE_MEDIA_PROCESSING",
        FOREGROUND_SERVICE_TYPE_SPECIAL_USE => "android.permission.FOREGROUND_SERVICE_SPECIAL_USE",
        _ => return None,
    })
}

fn fgs_type_label(bit: i32) -> &'static str {
    match bit {
        FOREGROUND_SERVICE_TYPE_DATA_SYNC => "dataSync",
        FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK => "mediaPlayback",
        FOREGROUND_SERVICE_TYPE_PHONE_CALL => "phoneCall",
        FOREGROUND_SERVICE_TYPE_LOCATION => "location",
        FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE => "connectedDevice",
        FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION => "mediaProjection",
        FOREGROUND_SERVICE_TYPE_CAMERA => "camera",
        FOREGROUND_SERVICE_TYPE_MICROPHONE => "microphone",
        FOREGROUND_SERVICE_TYPE_HEALTH => "health",
        FOREGROUND_SERVICE_TYPE_REMOTE_MESSAGING => "remoteMessaging",
        FOREGROUND_SERVICE_TYPE_SYSTEM_EXEMPTED => "systemExempted",
        FOREGROUND_SERVICE_TYPE_SHORT_SERVICE => "shortService",
        FOREGROUND_SERVICE_TYPE_FILE_MANAGEMENT => "fileManagement",
        FOREGROUND_SERVICE_TYPE_MEDIA_PROCESSING => "mediaProcessing",
        FOREGROUND_SERVICE_TYPE_SPECIAL_USE => "specialUse",
        _ => "unknown",
    }
}
