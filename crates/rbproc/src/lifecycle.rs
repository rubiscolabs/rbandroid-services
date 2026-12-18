//! Process lifecycle: `ProcessList.startProcessLocked`, `ActivityManagerService.attachApplicationLocked`,
//! `finishAttachApplicationInner`, `appDiedLocked`/`cleanUpApplicationRecordLocked`, crash-loop
//! handling (`AppErrors.handleAppCrashLocked`), isolated uid allocation, kill paths.

use std::collections::BTreeSet;

use crate::consts::*;
use crate::effects::*;
use crate::manager::*;
use crate::process::*;
use crate::types::*;

/// A request to have a process for `(process_name, app.uid)` running
/// (`ActivityManagerService.startProcessLocked` / `ProcessList.startProcessLocked`).
#[derive(Debug, Clone)]
pub struct StartRequest {
    pub process_name: String,
    pub app: AppInfo,
    pub hosting: HostingRecord,
    /// The caller believes the existing process (if any) is dead (`knownToBeDead`).
    pub known_to_be_dead: bool,
    /// `Intent.FLAG_FROM_BACKGROUND`: refuse if the process is "bad" (crash loop) instead of resetting it.
    pub from_background: bool,
    /// `Process.ZYGOTE_POLICY_FLAG_*`.
    pub zygote_policy_flags: i32,
    /// Start an isolated process (a fresh isolated uid is allocated).
    pub isolated: bool,
    /// Custom entry point for isolated processes (`runIsolatedEntryPoint` instead of `bindApplication`).
    pub isolated_entry_point: Option<(String, Vec<String>)>,
    /// A fixed uid for the isolated process instead of one from the isolated range (`startIsolatedProcess(..., uid, ...)`:
    /// the WebView relro creators run as `SHARED_RELRO_UID`).
    pub isolated_uid: Option<Uid>,
    pub abi_override: Option<String>,
}

impl StartRequest {
    pub fn new(app: &AppInfo, hosting: HostingRecord) -> Self {
        Self {
            process_name: app.process_name.clone(),
            app: app.clone(),
            hosting,
            known_to_be_dead: false,
            from_background: false,
            zygote_policy_flags: 0,
            isolated: false,
            isolated_entry_point: None,
            isolated_uid: None,
            abi_override: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartRefusal {
    /// The process crashed too often and the request came from the background.
    BadProcess,
    /// `checkPackageStartable` said no.
    NotStartable,
    /// The isolated uid pool is exhausted.
    NoIsolatedUid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartOutcome {
    /// A new process start was requested (`Effect::StartProcess` queued).
    Started(ProcId),
    /// The process already runs or is already starting.
    Existing(ProcId),
    Refused(StartRefusal),
}

impl StartOutcome {
    pub fn proc(&self) -> Option<ProcId> {
        match self {
            StartOutcome::Started(p) | StartOutcome::Existing(p) => Some(*p),
            StartOutcome::Refused(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachOutcome {
    /// `bindApplication` was sent.
    Bound(ProcId),
    /// Unknown process: it is killed (or told to exit).
    Dropped,
}

/// Result of `app_crashed` (`AppErrors.handleAppCrashLSPB`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CrashOutcome {
    /// The process was marked bad (crashed again within `MIN_CRASH_INTERVAL`, or over the crash limit).
    pub bad: bool,
    /// A running foreground/bound-foreground service may be restarted.
    pub try_again: bool,
}

impl ProcessManager {
    // ======================================================================================
    // start
    // ======================================================================================

    /// Ask for a process (`startProcessLocked`). Returns the record (existing or new) or why not.
    pub fn start_process(&mut self, now: Millis, req: StartRequest) -> StartOutcome {
        self.op(now, |m| m.start_process_inner(req))
    }

    pub(crate) fn start_process_inner(&mut self, req: StartRequest) -> StartOutcome {
        let key = (req.process_name.clone(), req.app.uid);
        let mut app: Option<ProcId> =
            if req.isolated { None } else { self.by_name.get(&key).copied() };

        if !req.isolated {
            if req.from_background {
                if self.bad.contains_key(&key) {
                    return StartOutcome::Refused(StartRefusal::BadProcess);
                }
            } else {
                // User-initiated start: forgive earlier crashes (AppErrors.resetProcessCrashTime,
                // clearBadProcess).
                self.crash_times.remove(&key);
                if self.bad.remove(&key).is_some() {
                    if let Some(a) = app {
                        self.prm(a).error.bad = false;
                    }
                }
            }
        }

        if let Some(a) = app {
            let rec = self.pr(a);
            if rec.pid > 0 {
                if (!req.known_to_be_dead && !rec.killed) || rec.thread.is_none() {
                    self.prm(a).packages.insert(req.app.package_name.clone());
                    return StartOutcome::Existing(a);
                }
                // An application record is attached to a previous process: clean it up now.
                let pid = rec.pid;
                self.kill_locked(a, EXIT_REASON_OTHER, 0, "old process attached");
                self.handle_app_died(a, pid, false, true);
                // The cleanup may have restarted the record itself (persistent process, launching
                // provider): then that start is the one the caller wants.
                if self.procs.get(&a).map(|r| r.pending_start).unwrap_or(false) {
                    self.prm(a).packages.insert(req.app.package_name.clone());
                    return StartOutcome::Existing(a);
                }
                app = None;
            } else if rec.pending_start {
                self.prm(a).packages.insert(req.app.package_name.clone());
                return StartOutcome::Existing(a);
            }
        }

        let (id, is_new) = match app {
            Some(a) => (a, false),
            None => match self.new_process_record(&req) {
                Some(id) => (id, true),
                None => return StartOutcome::Refused(StartRefusal::NoIsolatedUid),
            },
        };
        self.prm(id).packages.insert(req.app.package_name.clone());

        if !self.pkgs.is_package_startable(&req.app.package_name, user_id_of(req.app.uid)) {
            if is_new {
                self.discard_process_record(id);
            }
            return StartOutcome::Refused(StartRefusal::NotStartable);
        }

        self.start_process_record(id, req.zygote_policy_flags, req.abi_override.as_deref());
        StartOutcome::Started(id)
    }

    /// `ProcessList.newProcessRecordLocked` + `addProcessNameLocked`.
    fn new_process_record(&mut self, req: &StartRequest) -> Option<ProcId> {
        let app = &req.app;
        let uid = if req.isolated {
            match req.isolated_uid {
                Some(fixed) => fixed,
                None => self.allocate_isolated_uid(user_id_of(app.uid), req.hosting.uses_app_zygote)?,
            }
        } else {
            app.uid
        };
        let id = ProcId(self.next_proc);
        self.next_proc += 1;
        let persistent = app.flags & (APP_FLAG_SYSTEM | APP_FLAG_PERSISTENT)
            == (APP_FLAG_SYSTEM | APP_FLAG_PERSISTENT);
        let mut state = ProcessState::default();
        if persistent {
            state.max_adj = PERSISTENT_PROC_ADJ;
        }
        let rec = ProcessRecord {
            id,
            process_name: req.process_name.clone(),
            uid,
            info: app.clone(),
            user_id: user_id_of(app.uid),
            isolated: req.isolated,
            isolated_entry_point: req.isolated_entry_point.clone(),
            hosting: req.hosting.clone(),
            pid: 0,
            start_seq: 0,
            start_uid: uid,
            pending_start: false,
            start_uptime: self.now,
            bind_application_time: None,
            thread: None,
            pending_finish_attach: false,
            killed: false,
            killed_by_am: false,
            removed: false,
            persistent,
            waiting_to_kill: None,
            instrumentation: None,
            activities: ActivityState::default(),
            receivers: ReceiverState::default(),
            state,
            freezer: FreezerState::default(),
            error: ErrorState::default(),
            services: ProcServices::default(),
            providers: ProcProviders::default(),
            packages: BTreeSet::new(),
            lru_seq: 0,
        };
        self.procs.insert(id, rec);
        self.add_process_name(id);
        Some(id)
    }

    /// Undo `new_process_record` for a process that never started.
    fn discard_process_record(&mut self, id: ProcId) {
        self.remove_process_name(id);
        self.procs.remove(&id);
    }

    /// `ProcessList.addProcessNameLocked`.
    pub(crate) fn add_process_name(&mut self, id: ProcId) {
        let (name, uid) = {
            let r = self.pr(id);
            (r.process_name.clone(), r.uid)
        };
        self.by_name.insert((name, uid), id);
        self.uids.entry(uid).or_insert_with(|| {
            let mut u = crate::process::UidRecord::new(uid);
            u.ephemeral = false;
            u
        });
        let u = self.uids.get_mut(&uid).unwrap();
        u.num_procs += 1;
    }

    /// `ProcessList.removeProcessNameLocked`.
    pub(crate) fn remove_process_name(&mut self, id: ProcId) {
        let (name, uid, isolated) = match self.procs.get(&id) {
            Some(r) => (r.process_name.clone(), r.uid, r.isolated),
            None => return,
        };
        if self.by_name.get(&(name.clone(), uid)) == Some(&id) {
            self.by_name.remove(&(name, uid));
        }
        if let Some(u) = self.uids.get_mut(&uid) {
            u.num_procs = u.num_procs.saturating_sub(1);
            if u.num_procs == 0 {
                // enqueueUidChangeLocked(CHANGE_GONE | CHANGE_PROCSTATE); GONE implies IDLE
                // if the uid was not idle yet.
                let mut change = UID_CHANGE_GONE | UID_CHANGE_PROCSTATE;
                if !u.idle {
                    change |= UID_CHANGE_IDLE;
                }
                let ev = UidChange {
                    uid,
                    change,
                    proc_state: u.set_proc_state,
                    proc_state_seq: u.proc_state_seq,
                    capability: u.set_capability,
                    ephemeral: u.ephemeral,
                };
                self.uids.remove(&uid);
                self.emit(Effect::UidChanged(ev));
            }
        }
        if isolated {
            self.isolated_uids_in_use.remove(&uid);
        }
    }

    /// `IsolatedUidRange` allocation: lowest free isolated uid of `user`. App-zygote children use
    /// the app-zygote range (`90000..=98999`).
    fn allocate_isolated_uid(&mut self, user: UserId, app_zygote: bool) -> Option<Uid> {
        let (first, last) = if app_zygote {
            (FIRST_APP_ZYGOTE_ISOLATED_UID, LAST_APP_ZYGOTE_ISOLATED_UID)
        } else {
            (FIRST_ISOLATED_UID, LAST_ISOLATED_UID)
        };
        for app_id in first..=last {
            let uid = make_uid(user, app_id);
            if !self.isolated_uids_in_use.contains(&uid) {
                self.isolated_uids_in_use.insert(uid);
                return Some(uid);
            }
        }
        None
    }

    /// `ProcessList.startProcessLocked(ProcessRecord, ...)`: compute the zygote arguments and
    /// queue `Effect::StartProcess`.
    pub(crate) fn start_process_record(
        &mut self,
        id: ProcId,
        zygote_policy_flags: i32,
        abi_override: Option<&str>,
    ) -> bool {
        if self.pr(id).pending_start {
            return true;
        }
        // Clean residual state of a reused record.
        let old_pid = self.pr(id).pid;
        if old_pid > 0 {
            self.by_pid.remove(&old_pid);
            let seq = self.pr(id).start_seq;
            self.cancel(&TimerKind::ProcStart(id, seq));
            let r = self.prm(id);
            r.pid = 0;
            r.start_seq = 0;
        }

        let (info, uid, isolated, hosting, process_name) = {
            let r = self.pr(id);
            (r.info.clone(), r.uid, r.isolated, r.hosting.clone(), r.process_name.clone())
        };
        let user = user_id_of(info.uid);

        let mut gids = Vec::new();
        let mut mount_external = MOUNT_EXTERNAL_NONE;
        if !isolated {
            let perm_gids = self.perms.package_gids(&info.package_name, user);
            mount_external = self.perms.mount_external(uid, &info.package_name);
            let ext_access = self.perms.has_external_storage_access(uid, &info.package_name);
            gids = compute_gids_for_process(mount_external, uid, &perm_gids, ext_access);
        }

        let mut runtime_flags = 0;
        let debuggable = info.is_debuggable();
        if debuggable {
            runtime_flags |= ZYGOTE_DEBUG_ENABLE_JDWP
                | ZYGOTE_DEBUG_ENABLE_PTRACE
                | ZYGOTE_DEBUG_JAVA_DEBUGGABLE
                | ZYGOTE_DEBUG_ENABLE_CHECKJNI;
        }
        if info.flags & APP_FLAG_VM_SAFE_MODE != 0 {
            runtime_flags |= ZYGOTE_DEBUG_ENABLE_SAFEMODE;
        }
        if info.profileable_by_shell {
            runtime_flags |= ZYGOTE_PROFILE_FROM_SHELL;
        }
        if info.profileable {
            runtime_flags |= ZYGOTE_PROFILEABLE;
        }
        // Hidden-API enforcement policy bits (`app.info.getHiddenApiEnforcementPolicy()`).
        runtime_flags |= (info.hidden_api_policy & 3) << ZYGOTE_API_ENFORCEMENT_POLICY_SHIFT;
        if info.disable_test_api_checks {
            runtime_flags |= ZYGOTE_DISABLE_TEST_API_ENFORCEMENT_POLICY;
        }
        // PROPERTY_USE_APP_IMAGE_STARTUP_CACHE defaults to true.
        runtime_flags |= ZYGOTE_USE_APP_IMAGE_STARTUP_CACHE;

        let abi = abi_override
            .map(str::to_string)
            .or_else(|| info.primary_cpu_abi.clone())
            .unwrap_or_else(|| self.cfg.default_abi.clone());
        let instruction_set = info.primary_cpu_abi.as_ref().map(|_| instruction_set_for_abi(&abi));

        self.start_seq_counter += 1;
        let seq = self.start_seq_counter;
        let now = self.now;
        {
            let r = self.prm(id);
            r.pending_start = true;
            r.removed = false;
            r.killed = false;
            r.killed_by_am = false;
            r.start_seq = seq;
            r.start_uid = uid;
            r.start_uptime = now;
            r.error = ErrorState::default();
            if hosting.is_top_app {
                // Temporary hint so the scheduling group is not lost while attaching.
                r.state.has_foreground_activities = true;
            }
        }
        self.pending_starts.insert(seq, id);

        let zygote = if hosting.uses_webview_zygote {
            ZygoteKind::Webview
        } else if hosting.uses_app_zygote {
            ZygoteKind::AppZygote
        } else {
            ZygoteKind::Regular
        };
        let data_isolation_packages = if isolated {
            Vec::new()
        } else if info.shared_user_packages.is_empty() {
            vec![info.package_name.clone()]
        } else {
            info.shared_user_packages.clone()
        };
        let req = ProcessStartRequest {
            proc: id,
            start_seq: seq,
            entry_point: "android.app.ActivityThread".to_string(),
            process_name,
            uid,
            gid: uid,
            gids,
            runtime_flags,
            mount_external,
            target_sdk_version: info.target_sdk_version,
            se_info: info.se_info.clone(),
            abi,
            instruction_set,
            app_data_dir: info.data_dir.clone(),
            invoke_with: None,
            package_name: info.package_name.clone(),
            owner_uid: info.uid,
            zygote_policy_flags,
            is_top_app: hosting.is_top_app,
            disabled_compat_changes: Vec::new(),
            data_isolation_packages,
            zygote_args: vec![format!("seq={}", seq)],
            zygote,
            isolated,
            hosting,
            start_uptime: now,
        };
        self.emit(Effect::StartProcess(req));
        true
    }

    /// The zygote answered a `StartProcess` with the new pid
    /// (`ProcessList.handleProcessStartedLocked`). Returns false if the start is no longer
    /// valid (the process was killed meanwhile): the pid is killed.
    pub fn process_started(&mut self, now: Millis, start_seq: u64, pid: Pid) -> bool {
        self.op(now, |m| {
            let Some(id) = m.pending_starts.remove(&start_seq) else {
                return false;
            };
            m.handle_process_started(id, pid, start_seq, false)
        })
    }

    fn handle_process_started(&mut self, id: ProcId, pid: Pid, expected_seq: u64, attached: bool) -> bool {
        self.pending_starts.remove(&expected_seq);
        // isProcStartValidLocked
        let reason = {
            let r = self.pr(id);
            let mut why = String::new();
            if r.killed_by_am {
                why.push_str("killedByAm=true;");
            }
            if self.by_name.get(&(r.process_name.clone(), r.uid)) != Some(&id) {
                why.push_str("No entry in mProcessNames;");
            }
            if !r.pending_start {
                why.push_str("pendingStart=false;");
            }
            if r.start_seq > expected_seq {
                why.push_str("seq mismatch;");
            }
            if why.is_empty() { None } else { Some(why) }
        };
        if let Some(why) = reason {
            let (name, uid) = {
                let r = self.pr(id);
                (r.process_name.clone(), r.uid)
            };
            self.prm(id).pending_start = false;
            self.emit(Effect::KillProcess(KillRequest {
                proc: id,
                pid,
                uid,
                process_name: name,
                reason: EXIT_REASON_OTHER,
                subreason: 0,
                description: why,
            }));
            // doEarlyCleanupIfNecessaryLocked: the record never got a pid; drop it.
            if self.pr(id).pid == 0 && !self.pr(id).persistent {
                self.cleanup_never_started(id, "start not valid");
            }
            return false;
        }
        // A stale record may still own this pid.
        if let Some(&old) = self.by_pid.get(&pid) {
            if old != id && !self.pr(id).isolated {
                self.cleanup_application_record(old, pid, false, false, true);
                self.by_pid.remove(&pid);
                self.drop_record(old);
            }
        }
        {
            let r = self.prm(id);
            r.pid = pid;
            r.pending_start = false;
        }
        self.by_pid.insert(pid, id);
        if !attached {
            let at = self.now + self.cfg.proc_start_timeout;
            self.schedule(TimerKind::ProcStart(id, expected_seq), at);
        }
        true
    }

    /// The zygote failed to fork (`startProcessLocked` threw). Everything waiting on the
    /// process is failed (`forceStopPackageLocked(..., "start failure")`).
    pub fn process_start_failed(&mut self, now: Millis, start_seq: u64, reason: &str) {
        self.op(now, |m| {
            let Some(id) = m.pending_starts.remove(&start_seq) else {
                return;
            };
            if !m.procs.contains_key(&id) {
                return;
            }
            m.prm(id).pending_start = false;
            m.cleanup_never_started(id, reason);
        })
    }

    /// Fail and forget a record that never got a live pid.
    fn cleanup_never_started(&mut self, id: ProcId, reason: &str) {
        let (name, uid) = {
            let r = self.pr(id);
            (r.process_name.clone(), r.uid)
        };
        self.fail_waiters_of_unstarted_process(id);
        self.emit(Effect::ProcessStartFailed { proc: id, process_name: name, uid, reason: reason.to_string() });
        self.remove_process_name(id);
        self.drop_record(id);
    }

    /// Cleanup of everything that waited for a process that will never come up
    /// (`ActiveServices.processStartTimedOutLocked`, `cleanupAppInLaunchingProvidersLocked(app, true)`).
    fn fail_waiters_of_unstarted_process(&mut self, id: ProcId) {
        self.cleanup_app_in_launching_providers(id, true);
        self.process_start_timed_out_services(id);
        let seq = self.pr(id).start_seq;
        self.cancel(&TimerKind::ProcStart(id, seq));
        self.cancel(&TimerKind::BindApp(id, seq));
        self.cancel(&TimerKind::ProviderPublish(id));
    }

    /// Remove the record and every reference to it.
    pub(crate) fn drop_record(&mut self, id: ProcId) {
        if self.top_app == Some(id) {
            self.top_app = None;
        }
        if let Some(r) = self.procs.get(&id) {
            if r.pid > 0 && self.by_pid.get(&r.pid) == Some(&id) {
                let pid = r.pid;
                self.by_pid.remove(&pid);
            }
        }
        self.pending_starts.retain(|_, p| *p != id);
        self.timers.retain(|t| !timer_refers_to_proc(&t.kind, id));
        for s in self.services.values_mut() {
            if s.isolation_host_proc == Some(id) {
                s.isolation_host_proc = None;
            }
        }
        for p in self.providers.values_mut() {
            if p.launching_app == Some(id) {
                p.launching_app = None;
            }
            if p.proc == Some(id) {
                p.proc = None;
            }
        }
        self.procs.remove(&id);
    }

    pub(crate) fn on_proc_start_timeout(&mut self, id: ProcId, seq: u64) {
        let Some(r) = self.procs.get(&id) else { return };
        // Spurious if the process attached (timer was cancelled then) or was replaced.
        if r.start_seq != seq || r.is_running() {
            return;
        }
        let (pid, uid, name) = (r.pid, r.uid, r.process_name.clone());
        self.fail_waiters_of_unstarted_process(id);
        self.emit(Effect::ProcessStartFailed {
            proc: id,
            process_name: name.clone(),
            uid,
            reason: "start timeout".to_string(),
        });
        self.emit(Effect::KillProcess(KillRequest {
            proc: id,
            pid,
            uid,
            process_name: name,
            reason: EXIT_REASON_INITIALIZATION_FAILURE,
            subreason: 0,
            description: "start timeout".to_string(),
        }));
        self.remove_process_name(id);
        self.drop_record(id);
    }

    pub(crate) fn on_bind_application_timeout(&mut self, id: ProcId, seq: u64) {
        let Some(r) = self.procs.get(&id) else { return };
        if r.start_seq != seq || !r.pending_finish_attach {
            return;
        }
        let (pid, uid, name) = (r.pid, r.uid, r.process_name.clone());
        self.emit(Effect::AppNotResponding {
            proc: id,
            pid,
            uid,
            process_name: name,
            kind: AnrKind::BindApplication,
        });
    }

    // ======================================================================================
    // attach
    // ======================================================================================

    /// `IActivityManager.attachApplication(thread, startSeq)` called by the new process
    /// (`pid`/`uid` are the binder caller identity).
    pub fn attach_application(
        &mut self,
        now: Millis,
        pid: Pid,
        uid: Uid,
        thread: ThreadHandle,
        start_seq: u64,
    ) -> AttachOutcome {
        self.op(now, |m| m.attach_application_inner(pid, uid, thread, start_seq))
    }

    fn attach_application_inner(
        &mut self,
        pid: Pid,
        uid: Uid,
        thread: ThreadHandle,
        start_seq: u64,
    ) -> AttachOutcome {
        let mut app: Option<ProcId> = self.by_pid.get(&pid).copied();
        if let Some(a) = app {
            let r = self.pr(a);
            if r.start_uid != uid || r.start_seq != start_seq {
                // The pid is occupied by another record that has not been cleaned up.
                self.cleanup_application_record(a, pid, false, false, true);
                self.by_pid.remove(&pid);
                self.drop_record(a);
                app = None;
            }
        }
        if app.is_none() && start_seq > 0 {
            // The process attached before the zygote's answer was processed.
            if let Some(&pending) = self.pending_starts.get(&start_seq) {
                let ok = {
                    let r = self.pr(pending);
                    r.start_uid == uid && r.start_seq == start_seq
                };
                if ok && self.handle_process_started(pending, pid, start_seq, true) {
                    app = Some(pending);
                }
            }
        }
        let Some(app) = app else {
            // No pending record: drop the process.
            if pid > 0 {
                self.emit(Effect::KillProcess(KillRequest {
                    proc: ProcId(0),
                    pid,
                    uid,
                    process_name: String::new(),
                    reason: EXIT_REASON_OTHER,
                    subreason: 0,
                    description: "no pending application record".to_string(),
                }));
            } else {
                self.emit(Effect::ScheduleExit { thread });
            }
            return AttachOutcome::Dropped;
        };

        // Still attached to a previous process: clean it up first.
        if self.pr(app).thread.is_some() {
            self.handle_app_died(app, pid, true, true);
        }

        let now = self.now;
        let seq = self.pr(app).start_seq;
        let process_name = self.pr(app).process_name.clone();

        // setAttachingProcessStatesLSP
        self.set_attaching_states(app);
        {
            let r = self.prm(app);
            r.killed = false;
            r.killed_by_am = false;
            r.error = ErrorState::default();
            r.thread = Some(thread);
            r.pending_finish_attach = true;
            r.bind_application_time = Some(now);
        }
        self.cancel(&TimerKind::ProcStart(app, seq));

        // providers
        let providers = self.generate_application_providers(app);
        if !providers.is_empty() && self.app_in_launching_providers(app) {
            let at = now + self.cfg.content_provider_publish_timeout;
            self.schedule(TimerKind::ProviderPublish(app), at);
        }

        let r = self.pr(app);
        if let Some((entry, args)) = r.isolated_entry_point.clone() {
            self.emit(Effect::RunIsolatedEntryPoint { thread, entry_point: entry, args });
        } else {
            let (instr_name, instr_args, instr_watcher, instr_ui, sandbox, app_info) =
                match &r.instrumentation {
                    Some(i) => (
                        Some(i.class.clone()),
                        Some(i.arguments_handle),
                        i.watcher,
                        i.ui_automation,
                        i.is_sdk_in_sandbox,
                        i.target.clone(),
                    ),
                    None => (None, None, None, None, false, r.info.clone()),
                };
            let args = BindApplicationArgs {
                proc: app,
                thread,
                pid,
                process_name: process_name.clone(),
                app_info,
                sdk_sandbox_client_app_volume_uuid: None,
                sdk_sandbox_client_app_package: None,
                is_sdk_in_sandbox: sandbox,
                providers,
                instrumentation_name: instr_name,
                instrumentation_arguments_handle: instr_args,
                instrumentation_watcher: instr_watcher,
                instrumentation_ui_connection: instr_ui,
                debug_mode: 0,
                enable_binder_tracking: false,
                track_allocation: false,
                restricted_backup_mode: false,
                persistent: r.persistent,
                disabled_compat_changes: Vec::new(),
                loggable_compat_changes: Vec::new(),
                log_change_checks_to_statsd: false,
                start_requested_elapsed_time: r.start_uptime,
                start_requested_uptime: r.start_uptime,
            };
            self.emit(Effect::BindApplication(Box::new(args)));
        }
        let at = now + self.cfg.bind_application_timeout;
        self.schedule(TimerKind::BindApp(app, seq), at);
        self.touch_lru(app);
        let uid = self.pr(app).uid;
        self.emit(Effect::ProcessAttached { proc: app, pid, uid, process_name });
        AttachOutcome::Bound(app)
    }

    /// `IActivityManager.finishAttachApplication(startSeq, ...)`: `Application.onCreate` returned
    /// (providers are installed). Starts everything that waited for the process.
    pub fn finish_attach_application(&mut self, now: Millis, pid: Pid, uid: Uid, start_seq: u64) {
        self.op(now, |m| m.finish_attach_application_inner(pid, uid, start_seq))
    }

    fn finish_attach_application_inner(&mut self, pid: Pid, uid: Uid, start_seq: u64) {
        let Some(&app) = self.by_pid.get(&pid) else {
            if pid > 0 {
                self.emit(Effect::KillProcess(KillRequest {
                    proc: ProcId(0),
                    pid,
                    uid,
                    process_name: String::new(),
                    reason: EXIT_REASON_INITIALIZATION_FAILURE,
                    subreason: 0,
                    description: "finishAttachApplication from unknown pid".to_string(),
                }));
            }
            return;
        };
        {
            let r = self.pr(app);
            if r.start_uid != uid || r.start_seq != start_seq {
                self.kill_locked(app, EXIT_REASON_INITIALIZATION_FAILURE, 0, "wrong startSeq");
                return;
            }
            if !r.pending_finish_attach {
                return; // duplicate call
            }
        }
        let seq = self.pr(app).start_seq;
        self.cancel(&TimerKind::BindApp(app, seq));
        self.prm(app).pending_finish_attach = false;

        let (name, thread) = {
            let r = self.pr(app);
            (r.process_name.clone(), r.thread.unwrap())
        };
        // 1. rbtask: pending activities; rbbcast: pending broadcasts
        self.emit(Effect::ProcessReady { proc: app, pid, uid: self.pr(app).uid, process_name: name, thread });
        // 2. ActiveServices.attachApplicationLocked
        self.attach_application_services(app);
    }

    /// `OomAdjuster.setAttachingProcessStatesLSP`.
    fn set_attaching_states(&mut self, id: ProcId) {
        let awake = self.awake;
        let r = self.prm(id);
        let mut group = SCHED_GROUP_DEFAULT;
        let mut state = PROCESS_STATE_CACHED_EMPTY;
        let mut cap = PROCESS_CAPABILITY_CPU_TIME | PROCESS_CAPABILITY_IMPLICIT_CPU_TIME;
        if r.state.has_foreground_activities {
            if awake {
                group = SCHED_GROUP_TOP_APP;
                state = PROCESS_STATE_TOP;
            }
            cap = PROCESS_CAPABILITY_ALL;
        }
        r.state.cur_sched_group = group;
        r.state.cur_proc_state = state;
        r.state.cur_raw_proc_state = state;
        r.state.cur_capability = cap;
        r.state.cur_adj = FOREGROUND_APP_ADJ;
        r.state.cur_raw_adj = FOREGROUND_APP_ADJ;
        r.activities.forcing_to_important = false;
        r.activities.has_shown_ui = false;
    }

    // ======================================================================================
    // death
    // ======================================================================================

    /// The process with `pid` is gone (binder death of its `IApplicationThread`, SIGCHLD, or
    /// the Host finished a `KillProcess`). Runs the full cleanup fan-out.
    /// Returns the record that died, if the pid was known.
    pub fn process_died(&mut self, now: Millis, pid: Pid) -> Option<ProcId> {
        self.op(now, |m| {
            let id = *m.by_pid.get(&pid)?;
            if m.pr(id).thread.is_none() {
                // Death before it ever attached: a failed start.
                let seq = m.pr(id).start_seq;
                m.cancel(&TimerKind::ProcStart(id, seq));
                m.cleanup_never_started(id, "process died during start");
                return Some(id);
            }
            m.app_died(id, pid, true);
            Some(id)
        })
    }

    /// `appDiedLocked(app, pid, thread, fromBinderDied, reason)`.
    pub(crate) fn app_died(&mut self, id: ProcId, pid: Pid, _from_binder_died: bool) {
        if self.by_pid.get(&pid) != Some(&id) {
            return;
        }
        if !self.pr(id).killed {
            self.prm(id).killed = true;
        }
        self.handle_app_died(id, pid, false, true);
    }

    /// `handleAppDiedLocked`.
    pub(crate) fn handle_app_died(&mut self, id: ProcId, pid: Pid, restarting: bool, allow_restart: bool) {
        let kept = self.cleanup_application_record(id, pid, restarting, allow_restart, false);
        if !kept && !restarting {
            // Persistent records survive for restart bookkeeping; others vanish.
            let keep_record = self.procs.get(&id).map(|r| r.persistent && !r.isolated && !r.removed).unwrap_or(false);
            if !keep_record {
                self.drop_record(id);
            }
        }
    }

    /// `cleanUpApplicationRecordLocked`. Returns true when a replacement process start was queued.
    pub(crate) fn cleanup_application_record(
        &mut self,
        id: ProcId,
        pid: Pid,
        restarting: bool,
        allow_restart: bool,
        replacing_pid: bool,
    ) -> bool {
        let seq = self.pr(id).start_seq;
        // onCleanupApplicationRecordLSP
        {
            let r = self.prm(id);
            r.error = ErrorState::default();
            r.thread = None;
            r.pending_finish_attach = false;
            r.waiting_to_kill = None;
            r.receivers = ReceiverState::default();
        }
        self.cancel(&TimerKind::Freeze(id));
        self.cancel(&TimerKind::BindApp(id, seq));
        self.cancel(&TimerKind::ProcStart(id, seq));
        self.cancel(&TimerKind::ServiceExec(id));
        let mut restart = self.cleanup_providers_of_dead_process(id, allow_restart);
        // CachedAppOptimizer.onCleanupApplicationRecordLocked
        self.prm(id).freezer = FreezerState::default();

        // ActiveServices.killServicesLocked
        self.kill_services(id, allow_restart);

        let was_fg_activities = {
            let r = self.pr(id);
            r.state.rep_foreground_activities
        };
        if was_fg_activities {
            let (pid_, uid) = (self.pr(id).pid, self.pr(id).uid);
            self.emit(Effect::ForegroundActivitiesChanged { pid: pid_, uid, foreground: false });
        }

        let (persistent, isolated, removed) = {
            let r = self.pr(id);
            (r.persistent, r.isolated, r.removed)
        };
        let _ = isolated;
        if restarting {
            return false;
        }

        let info = {
            let r = self.pr(id);
            ProcessDied {
                proc: id,
                pid: r.pid.max(pid),
                uid: r.uid,
                process_name: r.process_name.clone(),
                user: r.user_id,
                persistent: r.persistent,
                will_restart: false,
                killed_by_am: r.killed_by_am,
                bad: r.error.bad || self.bad.contains_key(&(r.process_name.clone(), r.uid)),
                had_activities: r.activities.has_activities,
                was_foreground: r.state.rep_foreground_activities,
            }
        };

        if !persistent || isolated {
            if !replacing_pid {
                self.remove_process_name(id);
            }
            if self.top_app == Some(id) {
                self.top_app = None;
            }
        } else if !removed {
            restart = true;
        }

        let restarting_now = restart && allow_restart && !isolated;
        let mut info = info;
        info.will_restart = restarting_now;
        self.emit(Effect::ProcessDied(info));

        // forget the old incarnation's UID/process bookkeeping
        {
            let r = self.prm(id);
            r.state = ProcessState { max_adj: r.state.max_adj, ..ProcessState::default() };
            r.activities = ActivityState::default();
            r.instrumentation = None;
            r.providers.con_providers.clear();
        }

        if restarting_now {
            if pid > 0 {
                self.by_pid.remove(&pid);
            }
            if !self.by_name.contains_key(&(self.pr(id).process_name.clone(), self.pr(id).uid)) {
                self.add_process_name(id);
            }
            let r = self.prm(id);
            r.pending_start = false;
            r.pid = 0;
            r.hosting = HostingRecord::new(HostingType::Restart, &r.process_name.clone());
            self.start_process_record(id, 0, None);
            return true;
        } else if pid > 0 {
            self.by_pid.remove(&pid);
            self.prm(id).pid = 0;
        }
        false
    }

    // ======================================================================================
    // kill
    // ======================================================================================

    /// `ProcessRecord.killLocked`: ask the Host to kill the process. The record stays until the
    /// Host reports `process_died`.
    pub fn kill_process(&mut self, now: Millis, proc: ProcId, reason: i32, description: &str) {
        self.op(now, |m| {
            if m.procs.contains_key(&proc) {
                m.kill_locked(proc, reason, 0, description);
            }
        })
    }

    /// Kill by pid (`ActivityManager.killPids`, lmkd notifications).
    pub fn kill_pid(&mut self, now: Millis, pid: Pid, reason: i32, description: &str) -> bool {
        self.op(now, |m| match m.by_pid.get(&pid).copied() {
            Some(id) => {
                m.kill_locked(id, reason, 0, description);
                true
            }
            None => false,
        })
    }

    pub(crate) fn kill_locked(&mut self, id: ProcId, reason: i32, subreason: i32, description: &str) {
        let Some(r) = self.procs.get_mut(&id) else { return };
        if r.killed {
            return;
        }
        r.killed = true;
        r.killed_by_am = true;
        let (pid, uid, name) = (r.pid, r.uid, r.process_name.clone());
        r.freezer.pending_freeze = false;
        self.cancel(&TimerKind::Freeze(id));
        if pid > 0 {
            self.emit(Effect::KillProcess(KillRequest {
                proc: id,
                pid,
                uid,
                process_name: name,
                reason,
                subreason,
                description: description.to_string(),
            }));
        }
    }

    /// `ProcessList.removeProcessLocked`: kill and clean up immediately (no waiting for the
    /// death notification). `allow_restart` lets sticky services / launching providers restart.
    pub fn remove_process(&mut self, now: Millis, proc: ProcId, allow_restart: bool, reason: &str) {
        self.op(now, |m| m.remove_process_inner(proc, allow_restart, reason))
    }

    pub(crate) fn remove_process_inner(&mut self, id: ProcId, allow_restart: bool, reason: &str) {
        let Some(r) = self.procs.get(&id) else { return };
        let pid = r.pid;
        let pending = r.pending_start;
        if r.thread.is_some() {
            self.kill_locked(id, EXIT_REASON_OTHER, 0, reason);
            self.prm(id).removed = true;
            self.handle_app_died(id, pid, false, allow_restart);
        } else if pid > 0 {
            self.kill_locked(id, EXIT_REASON_OTHER, 0, reason);
            self.prm(id).removed = true;
            let seq = self.pr(id).start_seq;
            self.cancel(&TimerKind::ProcStart(id, seq));
            self.cleanup_never_started(id, reason);
        } else if pending {
            // Not forked yet: mark killed so the pid is killed when the zygote answers.
            self.kill_locked(id, EXIT_REASON_OTHER, 0, reason);
            self.prm(id).removed = true;
        } else {
            self.cleanup_never_started(id, reason);
        }
    }

    /// `killProcessesBelowForeground`/`killProcessesBelowAdj`: kill every process less important
    /// than `adj` (their last applied `setAdj > adj`). Returns how many were killed.
    pub fn kill_processes_below_adj(&mut self, now: Millis, adj: i32, reason: &str) -> usize {
        self.op(now, |m| {
            let victims: Vec<ProcId> = m
                .procs
                .values()
                .filter(|r| r.pid > 0 && !r.killed_by_am && r.state.set_adj > adj)
                .map(|r| r.id)
                .collect();
            let n = victims.len();
            for v in victims {
                m.kill_locked(v, EXIT_REASON_OTHER, 0, reason);
            }
            n
        })
    }

    /// `ActivityManager.forceStopPackage`/`killApplication`: kill every process of `package`
    /// for `user`, bring down its services, drop its providers; nothing restarts.
    pub fn force_stop_package(&mut self, now: Millis, package: &str, user: UserId) {
        self.op(now, |m| m.force_stop_package_inner(package, user))
    }

    pub(crate) fn force_stop_package_inner(&mut self, package: &str, user: UserId) {
        let victims: Vec<ProcId> = self
            .procs
            .values()
            .filter(|r| r.user_id == user && (r.packages.contains(package) || r.info.package_name == package))
            .map(|r| r.id)
            .collect();
        for v in victims {
            if self.procs.contains_key(&v) {
                self.remove_process_inner(v, false, "force stop");
            }
        }
        // Records of the package that are not in a process (pending / restarting).
        let svcs: Vec<ServiceId> = self
            .services
            .values()
            .filter(|s| s.user_id == user && s.info.name.package == package)
            .map(|s| s.id)
            .collect();
        for s in svcs {
            if self.services.contains_key(&s) {
                self.bring_down_service(s);
            }
        }
    }

    // ======================================================================================
    // crashes
    // ======================================================================================

    /// An app crashed (`handleApplicationCrash` from the process itself, native crash, ...).
    /// Does the crash-loop accounting of `AppErrors.handleAppCrashLSPB`; the process is then
    /// killed (or removed immediately when it became bad).
    pub fn app_crashed(&mut self, now: Millis, proc: ProcId, short_msg: &str, long_msg: &str) -> CrashOutcome {
        self.op(now, |m| m.app_crashed_inner(proc, short_msg, long_msg))
    }

    fn app_crashed_inner(&mut self, id: ProcId, short_msg: &str, long_msg: &str) -> CrashOutcome {
        let Some(r) = self.procs.get(&id) else {
            return CrashOutcome { bad: false, try_again: false };
        };
        let now = self.now;
        let key = (r.process_name.clone(), r.uid);
        let isolated = r.isolated;
        let persistent = r.persistent;
        let crash_time = if isolated { None } else { self.crash_times.get(&key).copied() };

        let try_again = self.inc_service_crash_count(id);

        let quick = crash_time.map(|t| now < t + self.cfg.min_crash_interval).unwrap_or(false);
        let over_limit = !isolated
            && self
                .crash_counts
                .get(&key)
                .map(|(first, n)| {
                    now < *first + self.cfg.process_crash_count_reset_interval
                        && *n >= self.cfg.process_crash_count_limit
                })
                .unwrap_or(false);
        let mut bad = false;
        if quick || over_limit {
            if !persistent {
                bad = true;
                if !isolated {
                    self.bad.insert(
                        key.clone(),
                        BadProcessInfo { time: now, short_msg: short_msg.to_string(), long_msg: long_msg.to_string() },
                    );
                    self.crash_times.remove(&key);
                    self.crash_counts.remove(&key);
                }
                let r = self.prm(id);
                r.error.bad = true;
                r.removed = true;
            }
        }
        if !isolated && !(bad) || (!isolated && bad) {
            // updateProcessCrashCountLBp / mProcessCrashTimes are only updated when the process stays
            // on the "not bad" path in the real code; for bad processes they were just cleared.
            if !bad {
                self.crash_times.insert(key.clone(), now);
                let e = self.crash_counts.entry(key.clone()).or_insert((now, 0));
                if e.1 == 0 || e.0 + self.cfg.process_crash_count_reset_interval < now {
                    *e = (now, 1);
                } else {
                    e.1 += 1;
                }
            }
        }
        if bad {
            self.remove_process_inner(id, try_again, "crash");
        } else {
            self.kill_locked(id, EXIT_REASON_CRASH, 0, short_msg);
        }
        CrashOutcome { bad, try_again }
    }

    /// `ProcessServiceRecord.incServiceCrashCountLocked`.
    fn inc_service_crash_count(&mut self, id: ProcId) -> bool {
        let now = self.now;
        let min_crash = self.cfg.min_crash_interval;
        let max_retry = self.cfg.bound_service_max_crash_retry;
        let bound_fg = self.pr(id).state.cur_proc_state == PROCESS_STATE_BOUND_FOREGROUND_SERVICE;
        let svcs: Vec<ServiceId> = self.pr(id).services.running_services.iter().copied().collect();
        let mut try_again = false;
        for s in svcs {
            let sr = self.srm(s);
            if now > sr.restart_time + min_crash {
                sr.crash_count = 1;
            } else {
                sr.crash_count += 1;
            }
            if sr.crash_count < max_retry && (sr.is_foreground || bound_fg) {
                try_again = true;
            }
        }
        try_again
    }
}

fn timer_refers_to_proc(k: &TimerKind, id: ProcId) -> bool {
    match k {
        TimerKind::ProcStart(p, _)
        | TimerKind::BindApp(p, _)
        | TimerKind::ServiceExec(p)
        | TimerKind::ServiceFgAnr(p, _)
        | TimerKind::ProviderPublish(p)
        | TimerKind::Freeze(p) => *p == id,
        _ => false,
    }
}

/// `ProcessList.computeGidsForProcess`.
pub fn compute_gids_for_process(
    mount_external: i32,
    uid: Uid,
    perm_gids: &[i32],
    external_storage_access: bool,
) -> Vec<i32> {
    let app_id = app_id_of(uid);
    let user = user_id_of(uid);
    let mut gids: Vec<i32> = perm_gids.to_vec();
    let shared_app_gid = if (FIRST_APPLICATION_UID..=LAST_APPLICATION_UID).contains(&app_id) {
        app_id - FIRST_APPLICATION_UID + FIRST_SHARED_APPLICATION_GID
    } else if (ROOT_UID..=FIRST_APPLICATION_UID).contains(&app_id) {
        app_id
    } else {
        -1
    };
    let cache_app_gid = if (FIRST_APPLICATION_UID..=LAST_APPLICATION_UID).contains(&app_id) {
        make_uid(user, app_id - FIRST_APPLICATION_UID + FIRST_APPLICATION_CACHE_GID)
    } else {
        -1
    };
    let user_gid = make_uid(user, SHARED_USER_GID);
    if shared_app_gid != -1 {
        gids.push(shared_app_gid);
    }
    if cache_app_gid != -1 {
        gids.push(cache_app_gid);
    }
    gids.push(user_gid);
    if mount_external == MOUNT_EXTERNAL_ANDROID_WRITABLE || mount_external == MOUNT_EXTERNAL_PASS_THROUGH {
        gids.push(make_uid(user, SDCARD_RW_GID));
        gids.push(EXT_DATA_RW_GID);
        gids.push(EXT_OBB_RW_GID);
    }
    if mount_external == MOUNT_EXTERNAL_INSTALLER {
        gids.push(EXT_OBB_RW_GID);
    }
    if mount_external == MOUNT_EXTERNAL_PASS_THROUGH {
        gids.push(MEDIA_RW_GID);
    }
    if external_storage_access {
        gids.push(EXTERNAL_STORAGE_GID);
    }
    gids
}

/// `VMRuntime.getInstructionSet(abi)`.
pub fn instruction_set_for_abi(abi: &str) -> String {
    match abi {
        "arm64-v8a" => "arm64",
        "armeabi-v7a" | "armeabi" => "arm",
        "x86" => "x86",
        "x86_64" => "x86_64",
        "riscv64" => "riscv64",
        "mips" => "mips",
        "mips64" => "mips64",
        other => other,
    }
    .to_string()
}
