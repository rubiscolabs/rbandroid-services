//! Fake world for the tests: package + permission databases and helpers that play the roles of
//! the zygote and of an app process (calling the same entry points the binder adapter calls).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use crate::*;

pub const T0: Millis = 1_000_000;

#[derive(Default)]
pub struct Db {
    pub services: BTreeMap<String, ServiceInfo>,
    pub providers: BTreeMap<String, ProviderInfo>,
    pub granted_all: BTreeSet<String>,
    pub granted: BTreeSet<(String, Uid)>,
    pub bg_exempt: BTreeSet<Uid>,
    pub persistent_pkgs: BTreeSet<String>,
    pub restricted: BTreeSet<Uid>,
    pub fgs_allowlist: BTreeSet<Uid>,
    pub unstartable: BTreeSet<String>,
    pub perm_gids: Vec<i32>,
    pub mount_external: i32,
    pub run_in_background_mode: i32,
    pub start_fg_op_mode: i32,
}

#[derive(Clone)]
pub struct Fake(pub Arc<Mutex<Db>>);

impl PackageInfoSource for Fake {
    fn resolve_service(&self, intent: &IntentRef, _user: UserId) -> Option<ServiceInfo> {
        self.0.lock().unwrap().services.get(&intent.key).cloned()
    }
    fn resolve_provider(&self, authority: &str, _user: UserId) -> Option<ProviderInfo> {
        self.0.lock().unwrap().providers.get(authority).cloned()
    }
    fn providers_for_process(&self, process_name: &str, uid: Uid) -> Vec<ProviderInfo> {
        let db = self.0.lock().unwrap();
        let mut v: Vec<ProviderInfo> = db
            .providers
            .values()
            .filter(|p| p.process_name == process_name && p.app.uid == uid)
            .cloned()
            .collect();
        v.dedup_by(|a, b| a.name == b.name);
        v.sort_by(|a, b| b.init_order.cmp(&a.init_order));
        v
    }
    fn is_package_startable(&self, package: &str, _user: UserId) -> bool {
        !self.0.lock().unwrap().unstartable.contains(package)
    }
    fn is_package_persistent(&self, package: &str) -> bool {
        self.0.lock().unwrap().persistent_pkgs.contains(package)
    }
}

impl PermissionSource for Fake {
    fn package_gids(&self, _package: &str, _user: UserId) -> Vec<i32> {
        self.0.lock().unwrap().perm_gids.clone()
    }
    fn mount_external(&self, _uid: Uid, _package: &str) -> i32 {
        self.0.lock().unwrap().mount_external
    }
    fn check_permission(&self, permission: &str, _pid: Pid, uid: Uid) -> bool {
        let db = self.0.lock().unwrap();
        db.granted_all.contains(permission) || db.granted.contains(&(permission.to_string(), uid))
    }
    fn background_check_exempt(&self, uid: Uid, _package: &str) -> bool {
        self.0.lock().unwrap().bg_exempt.contains(&uid)
    }
    fn run_in_background_mode(&self, _uid: Uid, _package: &str) -> i32 {
        self.0.lock().unwrap().run_in_background_mode
    }
    fn background_restricted(&self, uid: Uid, _package: &str) -> bool {
        self.0.lock().unwrap().restricted.contains(&uid)
    }
    fn start_foreground_op_mode(&self, _uid: Uid, _package: &str) -> i32 {
        self.0.lock().unwrap().start_fg_op_mode
    }
    fn fgs_start_allowlisted(&self, uid: Uid, _package: &str) -> bool {
        self.0.lock().unwrap().fgs_allowlist.contains(&uid)
    }
}

pub struct Booted {
    pub proc: ProcId,
    pub pid: Pid,
    pub uid: Uid,
    pub thread: ThreadHandle,
}

pub struct World {
    pub pm: ProcessManager,
    pub db: Arc<Mutex<Db>>,
    pub t: Millis,
    pub log: Vec<Effect>,
    /// Effects drained by `fx()` that the app simulator has not looked at yet.
    pub unhandled: Vec<Effect>,
    /// pid counter used by the random simulation.
    pub sim_pid: Pid,
    next_pid: Pid,
    next_handle: u64,
}

impl World {
    pub fn new() -> Self {
        Self::with_config(Config::default())
    }

    pub fn with_config(cfg: Config) -> Self {
        let db = Arc::new(Mutex::new(Db::default()));
        {
            let mut d = db.lock().unwrap();
            d.mount_external = MOUNT_EXTERNAL_DEFAULT;
            d.granted_all.insert("android.permission.FOREGROUND_SERVICE".into());
            for p in [
                "DATA_SYNC", "MEDIA_PLAYBACK", "PHONE_CALL", "LOCATION", "CONNECTED_DEVICE", "MEDIA_PROJECTION",
                "CAMERA", "MICROPHONE", "HEALTH", "REMOTE_MESSAGING", "SYSTEM_EXEMPTED", "FILE_MANAGEMENT",
                "MEDIA_PROCESSING", "SPECIAL_USE",
            ] {
                d.granted_all.insert(format!("android.permission.FOREGROUND_SERVICE_{}", p));
            }
        }
        let fake = Fake(db.clone());
        let mut pm = ProcessManager::new(cfg, Box::new(fake.clone()), Box::new(fake));
        pm.set_top_app(T0, None);
        let mut w = World { pm, db, t: T0, log: Vec::new(), unhandled: Vec::new(), sim_pid: 50_000, next_pid: 1000, next_handle: 1 };
        w.fx();
        w
    }

    pub fn handle(&mut self) -> u64 {
        self.next_handle += 1;
        self.next_handle
    }

    /// Drain and record effects; returns the newly produced ones.
    pub fn fx(&mut self) -> Vec<Effect> {
        let v = self.pm.take_effects();
        self.log.extend(v.iter().cloned());
        self.unhandled.extend(v.iter().cloned());
        v
    }

    pub fn advance(&mut self, ms: Millis) -> Vec<Effect> {
        self.t += ms;
        self.pm.tick(self.t);
        self.fx()
    }

    /// Advance in steps of `step` ms until `total` elapsed (fires timers in order).
    pub fn advance_stepped(&mut self, total: Millis, step: Millis) -> Vec<Effect> {
        let mut out = Vec::new();
        let mut done = 0;
        while done < total {
            let s = step.min(total - done);
            out.extend(self.advance(s));
            done += s;
        }
        out
    }

    // ---------------- package db ----------------

    pub fn app(&self, pkg: &str, uid: Uid) -> AppInfo {
        AppInfo::new(pkg, uid)
    }

    pub fn add_service(&self, app: &AppInfo, class: &str, f: impl FnOnce(&mut ServiceInfo)) -> IntentRef {
        let mut s = ServiceInfo::new(app, class);
        f(&mut s);
        let key = format!("svc:{}/{}", app.package_name, class);
        self.db.lock().unwrap().services.insert(key.clone(), s);
        IntentRef::new(&key, 0)
    }

    pub fn add_provider(&self, app: &AppInfo, class: &str, authority: &str, f: impl FnOnce(&mut ProviderInfo)) {
        let mut p = ProviderInfo::new(app, class, authority);
        f(&mut p);
        let mut db = self.db.lock().unwrap();
        for a in p.authorities() {
            db.providers.insert(a, p.clone());
        }
    }

    pub fn grant(&self, perm: &str, uid: Uid) {
        self.db.lock().unwrap().granted.insert((perm.to_string(), uid));
    }
    pub fn revoke_all(&self, perm: &str) {
        let mut db = self.db.lock().unwrap();
        db.granted_all.remove(perm);
    }

    // ---------------- zygote + app simulator ----------------

    /// Ask for a process and return its record.
    pub fn start(&mut self, app: &AppInfo) -> ProcId {
        let req = StartRequest::new(app, HostingRecord::new(HostingType::Activity, &app.package_name));
        let o = self.pm.start_process(self.t, req);
        self.fx();
        o.proc().expect("start refused")
    }

    /// The zygote forks the pending process: answers `process_started`; returns the pid.
    pub fn zygote_fork(&mut self, proc: ProcId) -> Pid {
        self.next_pid += 1;
        let pid = self.next_pid;
        let seq = self.pm.process(proc).unwrap().start_seq;
        assert!(self.pm.process_started(self.t, seq, pid), "process_started rejected");
        self.fx();
        pid
    }

    /// The forked process calls `attachApplication` and then `finishAttachApplication`.
    pub fn app_attach(&mut self, proc: ProcId, pid: Pid) -> Booted {
        let (uid, seq) = {
            let r = self.pm.process(proc).unwrap();
            (r.start_uid, r.start_seq)
        };
        let thread = ThreadHandle(pid as u64);
        let o = self.pm.attach_application(self.t, pid, uid, thread, seq);
        assert_eq!(o, AttachOutcome::Bound(proc));
        self.fx();
        self.pm.finish_attach_application(self.t, pid, uid, seq);
        self.fx();
        Booted { proc, pid, uid, thread }
    }

    /// Full cold start of an app process.
    pub fn boot(&mut self, app: &AppInfo) -> Booted {
        let p = self.start(app);
        let pid = self.zygote_fork(p);
        self.app_attach(p, pid)
    }

    /// Finish the start of an already requested (pending) process.
    pub fn boot_pending(&mut self, proc: ProcId) -> Booted {
        let pid = self.zygote_fork(proc);
        self.app_attach(proc, pid)
    }

    pub fn top(&mut self, proc: Option<ProcId>) {
        if let Some(p) = proc {
            let mut a = self.pm.process(p).unwrap().activities.clone();
            a.has_activities = true;
            a.visible = true;
            self.pm.set_activity_state(self.t, p, a);
        }
        self.pm.set_top_app(self.t, proc);
        self.fx();
    }

    pub fn activity_state(&mut self, p: ProcId, f: impl FnOnce(&mut ActivityState)) {
        let mut a = self.pm.process(p).unwrap().activities.clone();
        f(&mut a);
        self.pm.set_activity_state(self.t, p, a);
        self.fx();
    }

    pub fn adj(&self, p: ProcId) -> i32 {
        self.pm.process(p).unwrap().state.cur_adj
    }
    pub fn set_adj(&self, p: ProcId) -> i32 {
        self.pm.process(p).unwrap().state.set_adj
    }
    pub fn pstate(&self, p: ProcId) -> i32 {
        self.pm.process(p).unwrap().state.cur_proc_state
    }
    pub fn sched(&self, p: ProcId) -> i32 {
        self.pm.process(p).unwrap().state.cur_sched_group
    }

    /// Start a service (the caller is `caller`), run the app side of creating it
    /// (`serviceDoneExecuting` of create) and return its id.
    pub fn start_service_ok(&mut self, caller: Option<ProcId>, intent: &IntentRef, uid: Uid, pid: Pid) -> ServiceId {
        let mut req = StartServiceRequest::new(caller, intent.clone(), uid, pid, "caller.pkg");
        req.user = 0;
        let o = self.pm.start_service(self.t, req).unwrap();
        self.fx();
        assert!(matches!(o, StartServiceOutcome::Started(_)), "start_service: {:?}", o);
        self.find_service(intent)
    }

    pub fn find_service(&self, intent: &IntentRef) -> ServiceId {
        let info = self.db.lock().unwrap().services.get(&intent.key).cloned().unwrap();
        self.pm.find_service(&info.name, 0).expect("service record")
    }

    /// Simulate the app side of the service's pending lifecycle callbacks in `fx`:
    /// create -> done, bind -> publish, args -> done(START_STICKY).
    pub fn app_run_service_callbacks(&mut self, fx: &[Effect], start_result: i32) {
        for e in fx {
            match e {
                Effect::ScheduleCreateService { service, .. } => {
                    self.pm.service_done_executing(self.t, *service, SERVICE_DONE_EXECUTING_ANON, 0, 0).unwrap();
                }
                Effect::ScheduleBindService { service, binding, .. } => {
                    let h = BinderHandle(0x1000 + binding.0 as u64);
                    self.pm.publish_service(self.t, *service, *binding, Some(h)).unwrap();
                }
                Effect::ScheduleServiceArgs { service, args, .. } => {
                    for a in args {
                        self.pm
                            .service_done_executing(self.t, *service, SERVICE_DONE_EXECUTING_START, a.start_id, start_result)
                            .unwrap();
                    }
                }
                Effect::ScheduleUnbindService { service, .. } => {
                    self.pm.service_done_executing(self.t, *service, SERVICE_DONE_EXECUTING_ANON, 0, 0).unwrap();
                }
                Effect::ScheduleStopService { service, .. } => {
                    self.pm.service_done_executing(self.t, *service, SERVICE_DONE_EXECUTING_STOP, 0, 0).unwrap();
                }
                _ => {}
            }
        }
    }

    /// Run the app side of every service lifecycle effect not handled yet, until quiescent;
    /// returns every effect it handled.
    pub fn settle_services(&mut self, start_result: i32) -> Vec<Effect> {
        let mut all = Vec::new();
        for _ in 0..100 {
            self.fx();
            let batch = std::mem::take(&mut self.unhandled);
            if batch.is_empty() {
                break;
            }
            self.app_run_service_callbacks(&batch, start_result);
            all.extend(batch);
        }
        all
    }
}

// ---------------- effect queries ----------------

pub fn count(fx: &[Effect], f: impl Fn(&Effect) -> bool) -> usize {
    fx.iter().filter(|e| f(e)).count()
}
pub fn has(fx: &[Effect], f: impl Fn(&Effect) -> bool) -> bool {
    fx.iter().any(|e| f(e))
}
pub fn first<T>(fx: &[Effect], f: impl Fn(&Effect) -> Option<T>) -> Option<T> {
    fx.iter().find_map(|e| f(e))
}
pub fn all<T>(fx: &[Effect], f: impl Fn(&Effect) -> Option<T>) -> Vec<T> {
    fx.iter().filter_map(|e| f(e)).collect()
}
pub fn start_requests(fx: &[Effect]) -> Vec<ProcessStartRequest> {
    all(fx, |e| if let Effect::StartProcess(r) = e { Some(r.clone()) } else { None })
}
pub fn uid_changes(fx: &[Effect]) -> Vec<UidChange> {
    all(fx, |e| if let Effect::UidChanged(u) = e { Some(u.clone()) } else { None })
}
