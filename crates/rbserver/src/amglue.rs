//! Glue around the activity manager (`rbsvc-am`).
//!
//! * [`TaskBridge`]: the activity manager's `ProcessEventsSink` -> the activity-task service (`process_attached` when
//!   `finishAttachApplication` arrives, death, start failure) and -> the permission service (uid process state).
//! * [`TaskStarter`]: `rbsvc-task`'s `ProcessStarter` over the activity manager's `ProcessDirectory` (rbtask's
//!   `StartProcess` effect = `ActivityManagerInternal.startProcess`).
//! * [`PmBroadcasts`]: the package manager's `BroadcastSink` over `Core::broadcast_from_system`.
//! * [`AmKiller`]: the permission service's `ProcessKiller`.

use std::sync::{Arc, OnceLock};

use rbbcast::{BroadcastArgs, Intent as BcIntent, Value};
use rbpm::host::{Broadcast, Extra};
use rbproc::{HostingRecord, StartOutcome, StartRequest};
use rbsvc_am::{ActivityManager, Core, ProcessDirectory, ProcessEventsSink, ProcessInfoRef};
use rbsvc_perm::{PermService, UidStateEvents};
use rbsvc_pm::traits::BroadcastSink;
use rbsvc_task::{ProcessStartRequest, ProcessStarter, TaskService};

use crate::permglue::PermGlue;

pub struct TaskBridge {
    /// The notification service: foreground-service notifications are posted through it (`foreground_notification`).
    pub notify: OnceLock<rbsvc_notify::NotifyServer>,
    /// The package manager: a process start takes the package out of the stopped state (`ProcessList.startProcessLocked`).
    pub pm: OnceLock<Arc<crate::pmglue::Pkgs>>,
    pub task: OnceLock<TaskService>,
    pub am: OnceLock<Arc<Core>>,
    /// The package-manager service: an installer app that dies leaves no one to answer its install confirmation (`process_died`).
    pub pm_service: OnceLock<rbsvc_pm::PmService>,
    pub perm: Arc<PermService>,
    pub log: bool,
}

/// What a force-stopped package leaves behind in other services (`ActivityManagerService.forceStopPackageLocked` broadcasts
/// `ACTION_PACKAGE_RESTARTED`; the installer service abandons the stopped app's sessions, the notification service cancels its notifications).
pub struct ForceStopCleanup {
    pub pm: rbsvc_pm::PmService,
    pub notify: rbsvc_notify::NotifyServer,
    pub log: bool,
}

impl rbsvc_am::CodeHandler for ForceStopCleanup {
    fn codes(&self) -> &[u32] {
        &[]
    }
    fn transact(&self, _code: u32, _data: &mut rbbinder::Parcel, _reply: &mut rbbinder::Parcel, _flags: u32) -> rbbinder::StatusT {
        rbbinder::status::UNKNOWN_TRANSACTION
    }
    fn package_force_stopped(&self, package: &str, user_id: i32) {
        let n = self.pm.abandon_sessions_of_installer(package, false);
        self.notify.on_package_restarted(package, if user_id < 0 { 0 } else { user_id });
        if self.log || n > 0 {
            eprintln!("rbserver: am: force-stop {package} (user {user_id}): {n} install session(s) abandoned, notifications cancelled");
        }
    }
}

impl ProcessEventsSink for TaskBridge {
    /// `ActiveServices.postFgsNotificationLocked` / `cancelForegroundNotificationLocked`: the activity manager posts the notification a
    /// service gave to `startForeground` through `NotificationManagerInternal.enqueueNotification` (as the app, flag FOREGROUND_SERVICE)
    /// and cancels it when the service stops or leaves the foreground. Before this nothing posted it (stage 8: `getActiveNotifications` was empty).
    fn foreground_notification(&self, post: bool, package: &str, uid: i32, user: i32, id: i32, blob: Option<&rbsvc_am::NotificationBlob>) {
        let Some(n) = self.notify.get() else { return };
        let user = if user < 0 { 0 } else { user };
        if !post {
            let _ = n.remove_foreground_service_flag(package, id, user);
            use rbifaces::r#gen::android::app::i_notification_manager::INotificationManager;
            if let Err(e) = n.manager().cancel_notification_with_tag(package, package, "", id, user) {
                if self.log {
                    eprintln!("rbserver: am: cancel fgs notification {package}#{id}: {e:?}");
                }
            }
            return;
        }
        let Some(pr) = blob.and_then(|b| b.1.as_ref()) else { return };
        let mut p = pr.0.lock().unwrap_or_else(|e| e.into_inner());
        let parsed = (|| {
            p.set_data_position(0).ok()?;
            // class name (typed object), token, id, the typed-object marker of the Notification, then the Notification itself
            let _ = rbbinder::parcelable::read_typed_object::<rbabi_intent::ComponentName>(&mut p).ok()?;
            let _ = p.read_strong_binder().ok()?;
            let _ = p.read_i32().ok()?;
            if p.read_i32().ok()? == 0 {
                return None;
            }
            rbabi_notif::notification::Notification::read(&mut p).ok()
        })();
        drop(p);
        match parsed {
            Some(nt) => match n.enqueue_notification_from_foreground_service(package, package, uid, 0, None, id, nt, user) {
                Ok(o) if self.log => eprintln!("rbserver: am: fgs notification {package}#{id} posted: {o:?}"),
                Err(e) => eprintln!("rbserver: am: fgs notification {package}#{id} refused: {e:?}"),
                _ => {}
            },
            None => eprintln!("rbserver: am: fgs notification {package}#{id}: the Notification could not be read from the request"),
        }
    }

    fn process_attached(&self, p: ProcessInfoRef<'_>) {
        // `ProcessList.startProcessLocked`: `mPackageManagerInt.setPackageStoppedState(pkg, false, user)`. Without it a package stays
        // "stopped" for ever (an installed app that was launched, or whose receiver was started by an explicit broadcast) and
        // `FLAG_EXCLUDE_STOPPED_PACKAGES` (the default of every implicit broadcast) hides its manifest receivers: found by stage 8
        // (an app's own `sendBroadcast(action + package)` never reached its `<receiver>`).
        if let Some(pkgs) = self.pm.get() {
            use rbsvc_am::PackageQuery;
            for pkg in pkgs.packages_for_uid(p.uid) {
                let user = p.uid / 100000;
                let r = pkgs.pm.with_pm(|pm| pm.set_package_stopped_state(rbpm::pm::Caller::system(), &pkg, false, user));
                if let (Err(e), true) = (r, self.log) {
                    eprintln!("rbserver: am: unstop {pkg} failed: {e:?}");
                }
            }
        }
        if self.log {
            eprintln!("rbserver: am: process attached pid={} uid={} name={}", p.pid, p.uid, p.process_name);
        }
    }
    fn process_ready(&self, p: ProcessInfoRef<'_>) {
        if self.log {
            eprintln!("rbserver: am: process ready (finishAttachApplication) pid={} uid={} name={}", p.pid, p.uid, p.process_name);
        }
        let (Some(task), Some(am)) = (self.task.get(), self.am.get()) else { return };
        if let Some(s) = am.process_by_pid(p.pid) {
            task.process_attached(p.pid, p.uid, p.process_name, s.thread);
        }
    }
    fn process_start_failed(&self, process_name: &str, uid: i32, reason: &str) {
        eprintln!("rbserver: am: process start FAILED {process_name} uid={uid}: {reason}");
        if let Some(t) = self.task.get() {
            t.process_start_failed(process_name, uid);
        }
    }
    fn process_died(&self, d: &rbproc::ProcessDied) {
        eprintln!("rbserver: am: process died pid={} uid={} name={} killed_by_am={}", d.pid, d.uid, d.process_name, d.killed_by_am);
        if let Some(t) = self.task.get() {
            t.process_died(d.pid);
        }
        // the installer app's main process (named like the package) is gone: its sessions that wait for the user can never be answered
        if let Some(pm) = self.pm_service.get() {
            let n = pm.abandon_sessions_of_installer(&d.process_name, true);
            if n > 0 {
                eprintln!("rbserver: am: installer {} died: {n} session(s) waiting for the user abandoned", d.process_name);
            }
        }
    }
    fn uid_changed(&self, c: &rbproc::UidChange) {
        // UID_CHANGE_GONE = 1 << 0 (ActivityManager.UID_OBSERVER_GONE); the state is what rbperm tracks
        if c.proc_state == rbproc::PROCESS_STATE_NONEXISTENT {
            self.perm.uid_process_death(c.uid);
        } else {
            self.perm.uid_proc_state_changed(c.uid, c.proc_state, c.capability as u32);
        }
    }
}

pub struct TaskStarter {
    pub am: Arc<Core>,
    pub task: OnceLock<TaskService>,
}

impl ProcessStarter for TaskStarter {
    fn start(&self, req: ProcessStartRequest) -> Result<(), String> {
        let app = match &req.application_info {
            Some(a) => self.am.stores().put_app(a),
            None => return Err(format!("no ApplicationInfo for {}", req.process_name)),
        };
        let mut hosting = if req.is_top { HostingRecord::top_activity(&req.package) } else { HostingRecord::new(rbproc::HostingType::Activity, &req.package) };
        hosting.is_top_app = req.is_top;
        let mut sr = StartRequest::new(&app, hosting);
        sr.process_name = req.process_name.clone();
        match self.am.start_process(sr) {
            StartOutcome::Started(_) | StartOutcome::Existing(_) => Ok(()),
            StartOutcome::Refused(r) => Err(format!("start of {} refused: {r:?}", req.process_name)),
        }
    }
}

fn extra_value(e: &Extra) -> Value {
    match e {
        Extra::Bool(b) => Value::Bool(*b),
        Extra::Int(i) => Value::Int(*i),
        Extra::Str(s) => Value::Str(s.clone()),
        Extra::StrList(l) => Value::StrArray(l.clone()),
        Extra::IntList(l) => Value::IntArray(l.clone()),
    }
}

/// `PackageManager` -> activity manager.
pub struct PmBroadcasts {
    pub am: OnceLock<ActivityManager>,
    /// The WebView update service: it follows `PACKAGE_ADDED/REMOVED/CHANGED` of its providers.
    pub webview: OnceLock<Arc<crate::webviewglue::WebViewGlue>>,
    pub perm: Arc<PermGlue>,
    pub log: bool,
}

impl BroadcastSink for PmBroadcasts {
    fn broadcast(&self, b: &Broadcast) {
        // the package manager lock is released here: hand the permission service what the install produced first
        self.perm.sync();
        if let (Some(wv), Some(pkg)) = (self.webview.get(), b.data_package.as_ref()) {
            if b.action.starts_with("android.intent.action.PACKAGE_") {
                let (wv, action, pkg) = (wv.clone(), b.action.clone(), pkg.clone());
                let replacing = b.flag("android.intent.extra.REPLACING");
                let entire = match b.extras.get("android.intent.extra.changed_component_name_list") {
                    Some(Extra::StrList(l)) => l.iter().any(|c| *c == pkg),
                    _ => true,
                };
                pm_worker(Box::new(move || wv.on_package_broadcast(&action, &pkg, replacing, entire)));
            }
        }
        let Some(am) = self.am.get() else { return };
        let mut i = BcIntent::new(&b.action);
        if let Some(p) = &b.data_package {
            i = i.with_data(&format!("package:{p}"));
        }
        if let Some(p) = &b.target_package {
            i = i.with_package(p);
        }
        for (k, v) in &b.extras {
            i.extras.insert(k.clone(), extra_value(v));
        }
        i.extras.insert("android.intent.extra.user_handle".into(), Value::Int(b.user_id.max(0)));
        i.flags |= rbbcast::consts::flags::FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT;
        let mut a = BroadcastArgs::new(i, 1000, 0);
        a.user_id = b.user_id;
        a.caller_package = Some("android".into());
        if let Some(p) = &b.required_permission {
            a.required_permissions.push(p.clone());
        }
        // NEVER on the calling thread: the package manager flushes its deferred broadcasts from whichever thread makes the next `with_pm`
        // call, and the activity manager makes those calls UNDER ITS OWN LOCK (`ProcessManager::bind_service` -> `resolve_service` ->
        // `Shared::flush`). A synchronous `broadcast_from_system` then locked the AM core a second time on the same thread: on a cold data disk
        // (the first-boot scan leaves a full outbox) the AM deadlocked at the first bindService (docs/SYSTEM.md F40). One worker keeps the order.
        let (action, log) = (b.action.clone(), self.log);
        let am = am.core.clone();
        pm_worker(Box::new(move || match am.broadcast_from_system(a) {
            Ok(code) if log => eprintln!("rbserver: pm broadcast {action} -> {code}"),
            Err(e) => eprintln!("rbserver: pm broadcast {action} failed: {e:?}"),
            _ => {}
        }));
    }

    fn kill_app(&self, package: &str, uid: i32, user_id: i32, reason: &str) {
        if let Some(am) = self.am.get() {
            if self.log {
                eprintln!("rbserver: pm kill_app {package} uid={uid} ({reason})");
            }
            let (am, package) = (am.core.clone(), package.to_string());
            pm_worker(Box::new(move || am.force_stop_package(&package, user_id))); // same reason as `broadcast`
        }
    }
}

/// Runs the package manager's calls into the activity manager on one thread, in order, never under the caller's locks.
fn pm_worker(job: Box<dyn FnOnce() + Send>) {
    use std::sync::mpsc::{channel, Sender};
    use std::sync::Mutex;
    static TX: OnceLock<Mutex<Sender<Box<dyn FnOnce() + Send>>>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = channel::<Box<dyn FnOnce() + Send>>();
        let _ = std::thread::Builder::new().name("rbpm-am".into()).spawn(move || {
            for j in rx {
                j();
            }
        });
        Mutex::new(tx)
    });
    let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(job);
}

pub struct AmKiller {
    pub am: OnceLock<ActivityManager>,
}

impl rbsvc_perm::ProcessKiller for AmKiller {
    fn kill_uid(&self, uid: i32, reason: &str) {
        let Some(am) = self.am.get() else { return };
        // NEVER on the calling thread: the permission service is called by the package manager UNDER the package manager's lock
        // (`PermGlue::remove_permissions` on an uninstall), and `Core::with_pm` takes the activity manager's lock. The `rbpm-am` worker holds
        // the AM lock inside `broadcast_from_system` and then asks the package manager (`query_manifest` -> `package_state`): PM -> AM here
        // against AM -> PM there deadlocked the whole server on the second uninstall of a run (thread dump of stage 8: Binder:69_B in
        // `kill_uid`, `rbpm-am` in `Shared::with_pm`, every other binder thread on the AM lock). Same worker as the broadcasts: in order.
        let (core, reason) = (am.core.clone(), reason.to_string());
        pm_worker(Box::new(move || {
            let pids: Vec<i32> = core.with_pm(|pm, _| pm.all_processes().filter(|p| p.uid == uid && p.pid > 0).map(|p| p.pid).collect());
            eprintln!("rbserver: perm: kill uid {uid} ({reason}): pids {pids:?}");
            core.kill_pids(&pids, &reason);
        }));
    }
}

/// `DefaultBootInfo` with the one thing it gets wrong for Android 16: `coreSettings` must be `{"0": Bundle}` (the
/// device-aware core settings, docs/BOOT.md B4), not an empty bundle (the app NPEs in `handleSetCoreSettings`).
pub struct BootInfo(pub rbsvc_am::boot::DefaultBootInfo);

impl rbsvc_am::BootInfo for BootInfo {
    fn configuration(&self) -> rbabi_app::Configuration {
        let mut c = self.0.configuration();
        // the night mode as it is now (UiModeManager / the host's theme), not the boot-time default
        let night = crate::effectglue::UI_MODE_NIGHT_BITS.load(std::sync::atomic::Ordering::SeqCst);
        if night != 0 {
            c.ui_mode = (c.ui_mode & !rbabi_app::UI_MODE_NIGHT_MASK) | night;
        }
        c
    }
    fn compat_info(&self, app: &rbabi_app::ApplicationInfo) -> rbabi_app::CompatibilityInfo {
        self.0.compat_info(app)
    }
    fn core_settings(&self) -> rbabi_app::RawBundle {
        rbabi_app::RawBundle::core_settings_default_device()
    }
    fn application_shared_memory_fd(&self) -> rbabi_app::FdHandle {
        self.0.application_shared_memory_fd()
    }
    fn font_map(&self) -> Option<rbabi_app::SharedMemory> {
        self.0.font_map()
    }
    fn build_serial(&self, app: &rbabi_app::ApplicationInfo) -> Option<String> {
        self.0.build_serial(app)
    }
    fn autofill_options(&self, uid: i32) -> Option<rbabi_app::AutofillOptions> {
        self.0.autofill_options(uid)
    }
    fn content_capture_options(&self, uid: i32) -> Option<rbabi_app::ContentCaptureOptions> {
        self.0.content_capture_options(uid)
    }
    fn common_services(&self, isolated: bool) -> Vec<(String, Option<rbbinder::SpIBinder>)> {
        self.0.common_services(isolated)
    }
}
