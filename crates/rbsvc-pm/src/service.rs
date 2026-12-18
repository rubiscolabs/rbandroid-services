//! The state shared by the binder objects of the package manager (`package`, `IPackageInstaller`, the sessions)
//! and the entry points of the embedding server (boot, shell answers, timers).
//!
//! # Threading
//!
//! One `Mutex<PackageManager>`; every binder call is `Shared::with_pm`. The core runs a whole install
//! (`commit_session`: copy, native libraries, **dexopt**, database write) inside one `&mut self` call, so the lock
//! is held for that long and other queries wait for it: the core does not expose a finer grained split (docs/core/rbpm.md
//! "Synchronous"), and queries share the in-memory database with the install. What the adapter does to keep the lock
//! short and deadlock free: effects that call out to other services (broadcasts, kills, status receivers, the shell prompt,
//! installer callbacks) are queued by the host and delivered *after* the lock is released ([`crate::host`]); installd and the
//! permission manager are called under the lock (their answers are needed by the install) and must not call back into
//! the package manager. `Shared::flush` runs on the calling binder thread before the reply is written, so a caller sees its
//! own effects delivered when its call returns.

use std::sync::{Arc, Mutex, OnceLock};

use rbbinder::{DeathRecipient, Parcel, Parcelable, SpIBinder, Status};

use rbabi_intent::{Bundle, Intent};
use rbpm::consts::*;
use rbpm::host::{Broadcast, Extra, FeatureInfo, RoleSource, SessionEvent};
use rbpm::pm::{Caller, PackageManager, PmError};
use rbpm::scan::{BootReport, ScanPartition};
use rbpm::store::Store;
use rbpm::{Config, model::PackageSource};

use rbifaces::r#gen::android::content::pm::i_package_installer_callback::{IPackageInstallerCallback, PackageInstallerCallbackProxy};

use crate::host::{Deferred, HostState, ServiceHost};
use crate::sender::{STATUS_PENDING_USER_ACTION, fill_in_intent};
use crate::traits::*;

/// Everything an embedding server supplies.
pub struct Deps {
    pub config: Config,
    pub source: Box<dyn PackageSource + Send>,
    pub store: Box<dyn Store + Send>,
    pub installd: Arc<dyn InstalldApi>,
    pub perms: Arc<dyn PermissionHost>,
    pub broadcasts: Arc<dyn BroadcastSink>,
    pub prompt: Arc<dyn ShellPrompt>,
    pub intent_sender: Arc<dyn PendingIntentSender>,
    pub roles: Arc<dyn RoleSource + Send + Sync>,
    pub clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    pub features: Vec<FeatureInfo>,
}

struct NoRoles;
impl RoleSource for NoRoles {}

pub fn system_clock() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

impl Deps {
    /// The production wiring minus the seams that come from other crates: the APK parser is `RbapkSource`, the
    /// database lives in `store_dir` (`/data/system/rbpm` on a device), `intent_sender` is `IIntentSender.send`.
    pub fn new(
        config: Config,
        store_dir: &str,
        installd: Arc<dyn InstalldApi>,
        perms: Arc<dyn PermissionHost>,
        broadcasts: Arc<dyn BroadcastSink>,
        prompt: Arc<dyn ShellPrompt>,
    ) -> Deps {
        Deps {
            config,
            source: Box::new(rbpm::apk::RbapkSource::new()),
            store: Box::new(rbpm::store::FileStore::new(store_dir)),
            installd,
            perms,
            broadcasts,
            prompt,
            intent_sender: Arc::new(crate::sender::BinderIntentSender),
            roles: Arc::new(NoRoles),
            clock: Arc::new(system_clock),
            features: crate::host::default_system_features(),
        }
    }
}

struct CallbackReg {
    proxy: PackageInstallerCallbackProxy,
    binder: SpIBinder,
    user_id: i32,
    death: u64,
}

struct MonitorReg {
    binder: SpIBinder,
    user_id: i32,
    death: u64,
}

struct Reaper {
    shared: std::sync::Weak<Shared>,
    monitor: bool,
}

impl DeathRecipient for Reaper {
    fn binder_died(&self, who: &SpIBinder) {
        if let Some(s) = self.shared.upgrade() {
            if self.monitor {
                s.monitors.lock().unwrap().retain(|m| !m.binder.ptr_eq(who));
            } else {
                s.callbacks.lock().unwrap().retain(|c| !c.binder.ptr_eq(who));
            }
        }
    }
}

pub struct Shared {
    pm: Mutex<PackageManager>,
    pub state: Arc<HostState>,
    broadcasts: Arc<dyn BroadcastSink>,
    prompt: Arc<dyn ShellPrompt>,
    intent_sender: Arc<dyn PendingIntentSender>,
    pub(crate) perms: Arc<dyn PermissionHost>,
    callbacks: Mutex<Vec<CallbackReg>>,
    monitors: Mutex<Vec<MonitorReg>>,
    pub(crate) installer_binder: OnceLock<SpIBinder>,
    pub(crate) me: OnceLock<std::sync::Weak<Shared>>,
}

pub const IREMOTE_CALLBACK: &str = "android.os.IRemoteCallback";
pub const EXTRA_PACKAGE_MONITOR_CALLBACK_RESULT: &str = "android.content.pm.extra.EXTRA_PACKAGE_MONITOR_CALLBACK_RESULT";

fn caller_now() -> Caller {
    Caller { uid: rbbinder::calling_uid() as i32, pid: rbbinder::calling_pid() }
}

impl Shared {
    pub fn new(deps: Deps) -> Arc<Shared> {
        let state = Arc::new(HostState::new(deps.installd, deps.perms.clone(), deps.roles, deps.clock, deps.features));
        let pm = PackageManager::new(deps.config, Box::new(ServiceHost(state.clone())), deps.source, deps.store);
        let s = Arc::new(Shared {
            pm: Mutex::new(pm),
            state,
            broadcasts: deps.broadcasts,
            prompt: deps.prompt,
            intent_sender: deps.intent_sender,
            perms: deps.perms,
            callbacks: Mutex::new(vec![]),
            monitors: Mutex::new(vec![]),
            installer_binder: OnceLock::new(),
            me: OnceLock::new(),
        });
        let _ = s.me.set(Arc::downgrade(&s));
        s
    }

    /// Runs `f` with the package manager locked, then delivers the effects it queued (outside the lock).
    pub fn with_pm<R>(&self, f: impl FnOnce(&mut PackageManager) -> R) -> R {
        let r = {
            let mut g = self.pm.lock().unwrap_or_else(|e| e.into_inner());
            f(&mut g)
        };
        self.flush();
        r
    }

    /// Delivers queued effects in order. Called by `with_pm`; also public for embedders that poke the core.
    pub fn flush(&self) {
        for d in self.state.take_outbox() {
            match d {
                Deferred::Broadcast(b) => {
                    self.broadcasts.broadcast(&b);
                    self.notify_monitors(&b);
                }
                Deferred::Kill { package, uid, user_id, reason } => self.broadcasts.kill_app(&package, uid, user_id, &reason),
                Deferred::Status(id, st) => {
                    if let Some(target) = self.state.sender(id) {
                        let fill = fill_in_intent(&st);
                        let _ = self.intent_sender.send(&target, &fill);
                    }
                    if st.status != STATUS_PENDING_USER_ACTION && st.status != -2 {
                        self.state.release_sender(id);
                    }
                }
                Deferred::Prompt(req) => self.prompt.request_user_confirmation(&req),
                Deferred::Session(ev) => self.deliver_session_event(&ev),
            }
        }
    }

    // ---- installer callbacks -------------------------------------------------------------------------------------

    pub fn register_callback(&self, callback: &SpIBinder, user_id: i32) {
        let death = callback.link_to_death(Arc::new(Reaper { shared: self.me.get().cloned().unwrap_or_default(), monitor: false })).unwrap_or(0);
        self.callbacks.lock().unwrap().push(CallbackReg { proxy: PackageInstallerCallbackProxy::new(callback.clone()), binder: callback.clone(), user_id, death });
    }

    pub fn unregister_callback(&self, callback: &SpIBinder) {
        let mut cbs = self.callbacks.lock().unwrap();
        cbs.retain(|c| {
            let same = c.binder.ptr_eq(callback);
            if same && c.death != 0 {
                let _ = c.binder.unlink_to_death(c.death);
            }
            !same
        });
    }

    pub fn callback_count(&self) -> usize {
        self.callbacks.lock().unwrap().len()
    }

    fn deliver_session_event(&self, ev: &SessionEvent) {
        // a finished session (abandoned / expired / failed / done) closes its confirmation dialog, with or without callbacks
        if let SessionEvent::Finished(id, _) = ev {
            self.prompt.cancel_user_confirmation(*id);
        }
        // clone the proxies out of the lock: a callback may unregister itself
        let targets: Vec<(PackageInstallerCallbackProxy, i32)> = self.callbacks.lock().unwrap().iter().map(|c| (c.proxy.clone(), c.user_id)).collect();
        for (cb, user) in targets {
            // `PackageInstallerService.Callbacks`: a callback registered for a user (or ALL) gets that user's sessions; one user here.
            let _ = user;
            let _ = match ev {
                SessionEvent::Created(id) => cb.on_session_created(*id),
                SessionEvent::BadgingChanged(id) => cb.on_session_badging_changed(*id),
                SessionEvent::ActiveChanged(id, active) => cb.on_session_active_changed(*id, *active),
                SessionEvent::ProgressChanged(id, p) => cb.on_session_progress_changed(*id, *p),
                SessionEvent::Finished(id, ok) => cb.on_session_finished(*id, *ok),
            };
        }
    }

    // ---- package monitor callbacks (`registerPackageMonitorCallback`) ------------------------------------------------

    pub fn register_monitor(&self, callback: &SpIBinder, user_id: i32) {
        let death = callback.link_to_death(Arc::new(Reaper { shared: self.me.get().cloned().unwrap_or_default(), monitor: true })).unwrap_or(0);
        self.monitors.lock().unwrap().push(MonitorReg { binder: callback.clone(), user_id, death });
    }

    pub fn unregister_monitor(&self, callback: &SpIBinder) {
        self.monitors.lock().unwrap().retain(|m| {
            let same = m.binder.ptr_eq(callback);
            if same && m.death != 0 {
                let _ = m.binder.unlink_to_death(m.death);
            }
            !same
        });
    }

    fn notify_monitors(&self, b: &Broadcast) {
        const ALLOWED: &[&str] = &[
            "android.intent.action.PACKAGE_ADDED",
            "android.intent.action.PACKAGE_REMOVED",
            "android.intent.action.PACKAGE_CHANGED",
            "android.intent.action.UID_REMOVED",
            "android.intent.action.PACKAGES_SUSPENDED",
            "android.intent.action.PACKAGES_UNSUSPENDED",
            "android.intent.action.EXTERNAL_APPLICATIONS_AVAILABLE",
            "android.intent.action.EXTERNAL_APPLICATIONS_UNAVAILABLE",
            "android.intent.action.PACKAGE_DATA_CLEARED",
            "android.intent.action.PACKAGE_RESTARTED",
            "android.intent.action.PACKAGE_UNSTOPPED",
        ];
        if !ALLOWED.contains(&b.action.as_str()) {
            return;
        }
        let targets: Vec<(SpIBinder, i32)> = self.monitors.lock().unwrap().iter().map(|m| (m.binder.clone(), m.user_id)).collect();
        if targets.is_empty() {
            return;
        }
        // `PackageMonitorCallbackHelper.doNotifyCallbacksByAction`: Intent(action, package:<name>) + the broadcast extras + EXTRA_USER_HANDLE
        let mut intent = Intent::with_action(&b.action);
        if let Some(p) = &b.data_package {
            intent.set_data(Some(rbabi_intent::Uri::from_parts("package", p, None)));
        }
        let user = if b.user_id == USER_ALL { 0 } else { b.user_id };
        let ex = intent.extras_mut();
        for (k, v) in &b.extras {
            match v {
                Extra::Bool(x) => ex.put_bool(k.clone(), *x),
                Extra::Int(x) => ex.put_int(k.clone(), *x),
                Extra::Str(x) => ex.put_string(k.clone(), x.clone()),
                Extra::StrList(x) => ex.put_string_array(k.clone(), x.iter().cloned().map(Some).collect()),
                Extra::IntList(x) => ex.put_int_array(k.clone(), x.clone()),
            };
        }
        ex.put_int("android.intent.extra.user_handle", user);
        let mut result = Bundle::new();
        let _ = result.put_parcelable(EXTRA_PACKAGE_MONITOR_CALLBACK_RESULT, &intent);
        for (cb, user_id) in targets {
            if user_id != USER_ALL && user_id != user && b.user_id != USER_ALL {
                continue;
            }
            let mut d = Parcel::new();
            d.write_interface_token(IREMOTE_CALLBACK);
            d.write_i32(1);
            result.write_to_parcel(&mut d);
            let _ = cb.transact(rbbinder::FIRST_CALL_TRANSACTION, &d, rbbinder::FLAG_ONEWAY);
        }
    }

    pub fn package_version(&self, name: &str) -> i64 {
        self.with_pm(|pm| pm.settings().packages.get(name).map(|p| p.version_code).unwrap_or(-1))
    }

    /// `getPackageSizeInfo`: the `PackageStats` and whether installd could measure the app.
    pub fn package_sizes(&self, c: Caller, package: &str, user_id: i32) -> (rbabi_pm::PackageStats, bool) {
        let info = self.with_pm(|pm| pm.get_application_info(c, package, 0, user_id));
        let mut stats = rbabi_pm::PackageStats { package_name: Some(package.to_string()), user_handle: user_id, ..Default::default() };
        let Some(a) = info else { return (stats, false) };
        let mut paths = vec![a.source_dir.clone()];
        paths.extend(a.split_source_dirs.iter().cloned());
        match self.state.installd.app_size(package, user_id, a.uid % 100_000, &paths) {
            Some(v) => {
                stats.code_size = v[0];
                stats.data_size = v[1];
                stats.cache_size = v[2];
                stats.external_code_size = v[3];
                stats.external_data_size = v[4];
                stats.external_cache_size = v[5];
                (stats, true)
            }
            None => (stats, false),
        }
    }

    pub fn send_device_customization_ready(&self) {
        self.broadcasts.send_device_customization_ready();
    }

    pub fn launch_intent_sender(&self, package: &str, calling_package: &str, user_id: i32) -> Option<SpIBinder> {
        self.broadcasts.launch_intent_sender(package, calling_package, user_id)
    }

    // ---- identity and users --------------------------------------------------------------------------------------------

    pub fn caller(&self) -> Caller {
        caller_now()
    }

    /// `ActivityManager.handleIncomingUser(callingPid, callingUid, userId, allowAll, requireFull, name, null)`.
    /// `USER_CURRENT`/`USER_CURRENT_OR_SELF` become the calling user; another user (or `USER_ALL` when `allow_all`) needs
    /// `INTERACT_ACROSS_USERS_FULL` (or `INTERACT_ACROSS_USERS` when `!require_full`), which system/root/shell hold.
    pub fn resolve_user(&self, caller: Caller, user_id: i32, allow_all: bool, require_full: bool, name: &str) -> Result<i32, Status> {
        let me = caller.user_id();
        let user = if user_id == USER_CURRENT || user_id == -3 { me } else { user_id };
        if user == me {
            return Ok(user);
        }
        if caller.is_system_or_root_or_shell() {
            return Ok(user);
        }
        let full = self.perms.check_uid_permission(caller.uid, "android.permission.INTERACT_ACROSS_USERS_FULL");
        let some = self.perms.check_uid_permission(caller.uid, "android.permission.INTERACT_ACROSS_USERS");
        let allowed = full || (!require_full && some);
        if !allowed {
            let msg = format!(
                "Permission Denial: {name} asks to run as user {user_id} but is calling from uid {}; this requires android.permission.INTERACT_ACROSS_USERS_FULL{}",
                caller.uid,
                if require_full { "" } else { " or android.permission.INTERACT_ACROSS_USERS" }
            );
            return Err(Status::security(msg));
        }
        if user == USER_ALL && !allow_all {
            return Err(Status::illegal_argument(format!("Call does not support special user #{user}")));
        }
        Ok(user)
    }

    /// The `userId` of a query that works for any user the caller may see (`allowAll` false, `requireFull` false).
    pub fn user(&self, caller: Caller, user_id: i32, name: &str) -> Result<i32, Status> {
        self.resolve_user(caller, user_id, false, false, name)
    }
}

/// `PmError` -> the exception Java's `PackageManagerService` throws.
pub fn pm_err(e: PmError) -> Status {
    match e {
        PmError::IllegalArgument(m) => Status::illegal_argument(m),
        PmError::Security(m) => Status::security(m),
        PmError::IllegalState(m) => Status::illegal_state(m),
        PmError::NameNotFound(m) => Status::illegal_argument(m),
    }
}

/// The public face handed to the embedding server and to tests.
#[derive(Clone)]
pub struct PmService {
    pub(crate) shared: Arc<Shared>,
}

impl PmService {
    pub fn new(deps: Deps) -> PmService {
        PmService { shared: Shared::new(deps) }
    }

    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    /// Scans the partitions (`PackageManagerService`'s constructor): see `rbpm::scan`.
    pub fn boot(&self, partitions: &[ScanPartition]) -> BootReport {
        self.shared.with_pm(|pm| pm.boot(partitions))
    }

    /// `systemReady`-style notification the shell can use; also delivers the queued effects.
    pub fn flush(&self) {
        self.shared.flush();
    }

    /// The shell's answer to an install confirmation (`PackageInstaller.setPermissionsResult`, as the system).
    pub fn set_permissions_result(&self, session_id: i32, accepted: bool) -> Result<(), Status> {
        self.shared.with_pm(|pm| pm.set_permissions_result(Caller::system(), session_id, accepted)).map_err(pm_err)
    }

    /// The shell's answer to an uninstall confirmation (token = the id of the confirmation request).
    pub fn confirm_uninstall(&self, token: i32, accepted: bool) -> Result<(), Status> {
        self.shared.with_pm(|pm| pm.confirm_uninstall(Caller::system(), token, accepted)).map_err(pm_err)
    }

    /// Timer: the 3-day session expiry. Returns the expired ids.
    pub fn expire_sessions(&self) -> Vec<i32> {
        self.shared.with_pm(|pm| pm.expire_sessions())
    }

    pub fn on_user_added(&self, user_id: i32) {
        self.shared.with_pm(|pm| pm.on_user_added(user_id))
    }

    /// `AppsFilter.grantImplicitAccess` for the activity manager (an app started/bound another app's component).
    pub fn grant_implicit_access(&self, recipient_uid: i32, visible_uid: i32, retain_on_update: bool) -> bool {
        self.shared.with_pm(|pm| pm.grant_implicit_access(recipient_uid, visible_uid, retain_on_update))
    }

    /// The installer app `package` was force-stopped (`only_awaiting_user` false) or lost its process (true: only its sessions waiting for the
    /// user): the sessions are abandoned, which takes the shell's confirmation dialogs down. Returns how many.
    pub fn abandon_sessions_of_installer(&self, package: &str, only_awaiting_user: bool) -> usize {
        self.shared.with_pm(|pm| pm.abandon_sessions_of_installer(package, only_awaiting_user))
    }

    /// Escape hatch for the embedding server (activity manager queries with `resolve_for_start`, tests).
    pub fn with_pm<R>(&self, f: impl FnOnce(&mut PackageManager) -> R) -> R {
        self.shared.with_pm(f)
    }

    /// Installs the APK file (or directory with `base.apk` + splits) at `path` like a shell `pm install`, without going
    /// through a session. A single file is copied (the original is left alone) into a staging directory as `base.apk`;
    /// a directory is consumed (moved into place, like a committed session's stage directory).
    /// Used by the boot helper, tests and the `rbpm-install` CLI.
    pub fn install_path(&self, path: &str, installer: Option<&str>, user_id: i32) -> rbpm::install::InstallResult {
        let mut code_path = path.to_string();
        if std::path::Path::new(path).is_file() {
            let app_dir = self.shared.with_pm(|pm| pm.config().app_dir.clone());
            let stage = format!("{app_dir}/vmdl-install-{}-{}.tmp", std::process::id(), STAGE_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
            let staged = std::fs::create_dir_all(&stage).and_then(|_| std::fs::copy(path, format!("{stage}/base.apk")));
            if let Err(e) = staged {
                let _ = std::fs::remove_dir_all(&stage);
                return rbpm::install::InstallResult { return_code: INSTALL_FAILED_INSUFFICIENT_STORAGE, message: Some(format!("cannot stage {path}: {e}")), package_name: None, uid: -1, is_update: false, version_code: 0 };
            }
            code_path = stage;
        }
        let mut p = rbpm::install::InstallParams::new(&code_path);
        p.installer_package_name = installer.map(|s| s.to_string());
        p.user_id = user_id;
        p.install_flags = INSTALL_REPLACE_EXISTING;
        let r = self.shared.with_pm(|pm| pm.install_package(&p));
        if !r.ok() {
            let _ = std::fs::remove_dir_all(&code_path);
        }
        r
    }
}

static STAGE_COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
