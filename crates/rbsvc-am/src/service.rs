//! `activity`: the `android.app.IActivityManager` binder object.
//!
//! [`AmBinder`] is the `Remotable` that is registered. A transaction code is handled in one of three ways:
//!
//! 1. **by hand** ([`AmBinder::hand`]): the 27 methods the AIDL generator cannot marshal, plus the hot-path methods
//!    whose arguments Java peers leave `null` (see `rbabi_am::calls`). Decoded with `rbabi_am::calls`, answered here.
//! 2. **generated**: everything else goes to the generated `ActivityManagerStub<AmService>`, whose trait methods are
//!    implemented below; a method that is not implemented there is answered `UnsupportedOperationException` by the
//!    generated default (the table in `docs/svc/am.md` lists which).
//!
//! Caller identity is `rbbinder::calling_pid()` / `calling_uid()`; an app is identified by the `IApplicationThread`
//! binder it passes as `caller` (mapped to its `ProcId` by the thread table).

use std::sync::Arc;

use rbabi_am as am;
use rbabi_am::calls::{self, code};
use rbabi_am::{exception_reply, ServiceException};
use rbabi_app::Configuration;
use rbabi_intent::{Bundle, ComponentName, Intent, IntentFilter, PendingIntent};
use rbbinder::parcelable::write_typed_object;
use rbbinder::status::*;
use std::result::Result;
use rbbinder::{calling_pid, calling_uid, Parcel, Remotable, SpIBinder, Status, FLAG_ONEWAY};
use rbifaces::r#gen::android::app::i_activity_manager::{ActivityManagerStub, IActivityManager, DESCRIPTOR};

use crate::core::{binder_key, Core};
use crate::ops::*;
use crate::traits::NotificationBlob;

fn who() -> Caller {
    Caller { pid: calling_pid(), uid: calling_uid() as i32 }
}

fn opt(s: &str) -> Option<String> {
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

fn plain(s: Status) -> ServiceException {
    ServiceException::Plain(s)
}

/// The generated-trait implementation.
pub struct AmService {
    pub(crate) core: Arc<Core>,
}

fn st<T>(r: SResult<T>) -> rbbinder::Result<T> {
    r.map_err(|e| match e {
        ServiceException::Plain(s) => s,
        // reachable only for the Parcelable exceptions of setServiceForeground/startService, which are handled by hand
        ServiceException::Parcelable { message, .. } => Status::illegal_state(message),
    })
}

impl AmService {
    fn system_only(&self, what: &str) -> rbbinder::Result<()> {
        let w = who();
        if w.uid == 0 || w.uid == rbproc::SYSTEM_UID || w.uid == 2000 {
            Ok(())
        } else {
            Err(Status::security(format!("Permission Denial: {what} from pid={}, uid={}", w.pid, w.uid)))
        }
    }

    fn require(&self, perm: &str, what: &str) -> rbbinder::Result<()> {
        st(self.core.enforce_permission(perm, who(), what))
    }
}

impl IActivityManager for AmService {
    // ---- observers ----
    fn register_uid_observer(&self, observer: &SpIBinder, which: i32, cutpoint: i32, _calling_package: &str) -> rbbinder::Result<()> {
        let w = who();
        if rbproc::user_id_of(w.uid) >= 0 && w.uid >= 99000 && w.uid <= 99999 {
            return Err(Status::security("isolated process cannot register a uid observer"));
        }
        self.core.register_uid_observer(observer, which, cutpoint, w, None);
        Ok(())
    }
    fn unregister_uid_observer(&self, observer: &SpIBinder) -> rbbinder::Result<()> {
        self.core.remove_uid_observer(observer);
        Ok(())
    }
    fn register_uid_observer_for_uids(&self, observer: &SpIBinder, which: i32, cutpoint: i32, _p: &str, uids: &[i32]) -> rbbinder::Result<SpIBinder> {
        self.core.register_uid_observer(observer, which, cutpoint, who(), Some(uids.to_vec()));
        Ok(observer.clone())
    }
    fn add_uid_to_observer(&self, observer_token: &SpIBinder, _p: &str, uid: i32) -> rbbinder::Result<()> {
        self.core.change_observed_uid(binder_key(observer_token), uid, true);
        Ok(())
    }
    fn remove_uid_from_observer(&self, observer_token: &SpIBinder, _p: &str, uid: i32) -> rbbinder::Result<()> {
        self.core.change_observed_uid(binder_key(observer_token), uid, false);
        Ok(())
    }
    fn is_uid_active(&self, uid: i32, _p: &str) -> rbbinder::Result<bool> {
        Ok(self.core.is_uid_active(uid))
    }
    fn get_uid_process_state(&self, uid: i32, _p: &str) -> rbbinder::Result<i32> {
        Ok(self.core.uid_proc_state(uid))
    }
    fn get_binding_uid_process_state(&self, uid: i32, _p: &str) -> rbbinder::Result<i32> {
        Ok(self.core.uid_proc_state(uid))
    }
    fn get_uid_process_capabilities(&self, uid: i32, _p: &str) -> rbbinder::Result<i32> {
        Ok(self.core.uid_capabilities(uid))
    }
    fn get_uid_last_idle_elapsed_time(&self, _uid: i32, _p: &str) -> rbbinder::Result<i64> {
        Ok(-1)
    }
    fn check_permission(&self, permission: &str, pid: i32, uid: i32) -> rbbinder::Result<i32> {
        Ok(if self.core.check_permission(permission, pid, uid) { 0 } else { -1 })
    }
    fn check_permission_for_device(&self, permission: &str, pid: i32, uid: i32, _device_id: i32) -> rbbinder::Result<i32> {
        self.check_permission(permission, pid, uid)
    }
    fn log_fgs_api_begin(&self, _a: i32, _u: i32, _p: i32) -> rbbinder::Result<()> {
        Ok(())
    }
    fn log_fgs_api_end(&self, _a: i32, _u: i32, _p: i32) -> rbbinder::Result<()> {
        Ok(())
    }
    fn log_fgs_api_state_changed(&self, _a: i32, _s: i32, _u: i32, _p: i32) -> rbbinder::Result<()> {
        Ok(())
    }
    fn register_process_observer(&self, observer: &SpIBinder) -> rbbinder::Result<()> {
        self.require("android.permission.SET_ACTIVITY_WATCHER", "registerProcessObserver()")?;
        self.core.add_process_observer(observer.clone());
        Ok(())
    }
    fn unregister_process_observer(&self, observer: &SpIBinder) -> rbbinder::Result<()> {
        self.core.remove_process_observer(observer);
        Ok(())
    }

    // ---- broadcasts (the rest is by hand) ----
    fn unregister_receiver(&self, receiver: &SpIBinder) -> rbbinder::Result<()> {
        self.core.unregister_receiver(receiver);
        Ok(())
    }
    fn get_registered_intent_filters(&self, receiver: &SpIBinder) -> rbbinder::Result<Vec<IntentFilter>> {
        Ok(self.core.registered_intent_filters(receiver))
    }
    fn unbroadcast_intent(&self, _caller: &SpIBinder, intent: &Intent, user_id: i32) -> rbbinder::Result<()> {
        st(self.core.unbroadcast_intent(intent.clone(), user_id, who()))
    }

    // ---- attach ----
    fn attach_application(&self, app: &SpIBinder, start_seq: i64) -> rbbinder::Result<()> {
        self.core.attach_application(app.clone(), who(), start_seq);
        Ok(())
    }
    fn attach_native_application(&self, _t: &SpIBinder, _s: i64) -> rbbinder::Result<()> {
        Ok(())
    }
    fn finish_attach_application(&self, start_seq: i64, _ts: i64) -> rbbinder::Result<()> {
        self.core.finish_attach_application(who(), start_seq);
        Ok(())
    }

    // ---- providers ----
    fn ref_content_provider(&self, connection: &SpIBinder, stable: i32, unstable: i32) -> rbbinder::Result<bool> {
        st(self.core.ref_content_provider(connection, stable, unstable))
    }
    fn remove_content_provider(&self, connection: &SpIBinder, stable: bool) -> rbbinder::Result<()> {
        st(self.core.remove_content_provider(connection, stable))
    }
    fn unstable_provider_died(&self, connection: &SpIBinder) -> rbbinder::Result<()> {
        st(self.core.unstable_provider_died(connection))
    }
    fn remove_content_provider_external(&self, name: &str, token: &SpIBinder) -> rbbinder::Result<()> {
        st(self.core.remove_content_provider_external(name, token, 0, who()))
    }
    fn remove_content_provider_external_as_user(&self, name: &str, token: &SpIBinder, user_id: i32) -> rbbinder::Result<()> {
        st(self.core.remove_content_provider_external(name, token, user_id, who()))
    }

    // ---- services ----
    fn unbind_service(&self, connection: &SpIBinder) -> rbbinder::Result<bool> {
        Ok(self.core.unbind_service(connection))
    }
    fn unbind_finished(&self, token: &SpIBinder, bind_token: &SpIBinder) -> rbbinder::Result<()> {
        st(self.core.unbind_finished(token, bind_token))
    }
    fn service_done_executing(&self, token: &SpIBinder, type_: i32, start_id: i32, res: i32) -> rbbinder::Result<()> {
        st(self.core.service_done_executing(token, type_, start_id, res))
    }
    fn stop_service_token(&self, _class_name: &ComponentName, token: &SpIBinder, start_id: i32) -> rbbinder::Result<bool> {
        Ok(self.core.stop_service_token(token, start_id))
    }
    fn get_foreground_service_type(&self, _class_name: &ComponentName, token: &SpIBinder) -> rbbinder::Result<i32> {
        Ok(self.core.foreground_service_type(token))
    }
    fn peek_service(&self, service: &Intent, resolved_type: &str, _calling_package: &str) -> rbbinder::Result<SpIBinder> {
        self.core.peek_service(service.clone(), opt(resolved_type), who()).ok_or(Status::Transport(UNEXPECTED_NULL))
    }
    fn update_service_group(&self, _c: &SpIBinder, _g: i32, _i: i32) -> rbbinder::Result<()> {
        Ok(())
    }
    fn update_service_bindings(&self, _u: &[rbifaces::r#gen::android::app::bind_update_info::BindUpdateInfo]) -> rbbinder::Result<()> {
        Ok(())
    }
    fn should_service_time_out(&self, _c: &ComponentName, _t: &SpIBinder) -> rbbinder::Result<bool> {
        Ok(false)
    }
    fn has_service_time_limit_exceeded(&self, _c: &ComponentName, _t: &SpIBinder) -> rbbinder::Result<bool> {
        Ok(false)
    }
    fn get_running_service_control_panel(&self, _s: &ComponentName) -> rbbinder::Result<PendingIntent> {
        Err(Status::unsupported("IActivityManager.getRunningServiceControlPanel"))
    }

    // ---- configuration ----
    fn get_configuration(&self) -> rbbinder::Result<Configuration> {
        Ok(self.core.host.boot.configuration())
    }
    fn update_configuration(&self, _values: &Configuration) -> rbbinder::Result<bool> {
        self.require("android.permission.CHANGE_CONFIGURATION", "updateConfiguration()")?;
        Ok(false)
    }
    fn update_persistent_configuration(&self, _v: &Configuration) -> rbbinder::Result<()> {
        self.require("android.permission.CHANGE_CONFIGURATION", "updatePersistentConfiguration()")
    }
    fn update_persistent_configuration_with_attribution(&self, _v: &Configuration, _p: &str, _a: &str) -> rbbinder::Result<()> {
        self.require("android.permission.CHANGE_CONFIGURATION", "updatePersistentConfiguration()")
    }
    fn update_mcc_mnc_configuration(&self, _mcc: &str, _mnc: &str) -> rbbinder::Result<bool> {
        self.require("android.permission.CHANGE_CONFIGURATION", "updateMccMncConfiguration()")?;
        Ok(false)
    }

    // ---- kills ----
    fn kill_background_processes(&self, package_name: &str, user_id: i32) -> rbbinder::Result<()> {
        let w = who();
        if !self.core.check_permission("android.permission.KILL_BACKGROUND_PROCESSES", w.pid, w.uid)
            && !self.core.check_permission("android.permission.RESTART_PACKAGES", w.pid, w.uid)
        {
            return Err(Status::security(format!(
                "Permission Denial: killBackgroundProcesses() from pid={}, uid={} requires android.permission.KILL_BACKGROUND_PROCESSES",
                w.pid, w.uid
            )));
        }
        let user = st(self.core.handle_incoming_user(w, user_id, true, "killBackgroundProcesses"))?;
        self.core.kill_background_processes(package_name, user);
        Ok(())
    }
    fn kill_all_background_processes(&self) -> rbbinder::Result<()> {
        self.require("android.permission.KILL_ALL_BACKGROUND_PROCESSES", "killAllBackgroundProcesses()")?;
        self.core.kill_all_background_processes();
        Ok(())
    }
    fn kill_pids(&self, pids: &[i32], reason: &str, _secure: bool) -> rbbinder::Result<bool> {
        self.system_only("killPids()")?;
        Ok(self.core.kill_pids(pids, reason))
    }
    fn start_instrumentation(&self, class_name: &ComponentName, _profile_file: &str, flags: i32, arguments: Option<&Bundle>, watcher: Option<&SpIBinder>, connection: Option<&SpIBinder>, user_id: i32, _abi_override: &str) -> rbbinder::Result<bool> {
        // AMS: a user build lets root, the shell, the system and a process that is itself instrumented (a test starting another instrumentation) in
        if !self.core.has_active_instrumentation(calling_pid()) {
            self.system_only("startInstrumentation()")?;
        }
        let user = if user_id < 0 { 0 } else { user_id };
        match self.core.start_instrumentation(class_name, flags, arguments, watcher, connection, user, calling_pid(), calling_uid() as i32) {
            Ok(b) => Ok(b),
            Err(m) => Err(Status::illegal_argument(m)),
        }
    }
    fn add_instrumentation_results(&self, _target: &SpIBinder, _results: &Bundle) -> rbbinder::Result<()> {
        Ok(())
    }
    fn finish_instrumentation(&self, target: &SpIBinder, result_code: i32, results: &Bundle) -> rbbinder::Result<()> {
        self.core.finish_instrumentation(target, result_code, results);
        Ok(())
    }
    fn start_delegate_shell_permission_identity(&self, uid: i32, permissions: &[String]) -> rbbinder::Result<()> {
        // ActivityManagerService: only the shell (or root) may delegate its identity
        let w = who();
        if w.uid != 2000 && w.uid != 0 {
            return Err(Status::security(format!("Permission Denial: startDelegateShellPermissionIdentity from pid={}, uid={}", w.pid, w.uid)));
        }
        self.core.host.perms.start_shell_delegate(w.uid, uid, permissions);
        Ok(())
    }
    fn stop_delegate_shell_permission_identity(&self) -> rbbinder::Result<()> {
        let w = who();
        if w.uid != 2000 && w.uid != 0 {
            return Err(Status::security(format!("Permission Denial: stopDelegateShellPermissionIdentity from pid={}, uid={}", w.pid, w.uid)));
        }
        self.core.host.perms.stop_shell_delegate(w.uid);
        Ok(())
    }
    fn force_stop_package(&self, package_name: &str, user_id: i32) -> rbbinder::Result<()> {
        self.require("android.permission.FORCE_STOP_PACKAGES", "forceStopPackage()")?;
        let user = st(self.core.handle_incoming_user(who(), user_id, true, "forceStopPackage"))?;
        self.core.force_stop_package(package_name, user);
        Ok(())
    }
    fn force_stop_package_even_when_stopping(&self, package_name: &str, user_id: i32) -> rbbinder::Result<()> {
        self.force_stop_package(package_name, user_id)
    }
    fn kill_application(&self, pkg: &str, _app_id: i32, user_id: i32, _reason: &str, _exit: i32) -> rbbinder::Result<()> {
        self.require("android.permission.FORCE_STOP_PACKAGES", "killApplication()")?;
        self.core.force_stop_package(pkg, user_id.max(0));
        Ok(())
    }
    fn kill_application_process(&self, process_name: &str, uid: i32) -> rbbinder::Result<()> {
        self.system_only("killApplicationProcess()")?;
        self.core.with_pm(|m, now| {
            let pids: Vec<i32> = m.all_processes().filter(|p| p.uid == uid && p.process_name == process_name && p.pid > 0).map(|p| p.pid).collect();
            for pid in pids {
                m.kill_pid(now, pid, rbproc::EXIT_REASON_OTHER, "killApplicationProcess");
            }
        });
        Ok(())
    }
    fn kill_uid(&self, app_id: i32, user_id: i32, _reason: &str) -> rbbinder::Result<()> {
        self.system_only("killUid()")?;
        let uid = user_id * 100_000 + app_id;
        self.core.with_pm(|m, now| {
            let pids: Vec<i32> = m.all_processes().filter(|p| p.uid == uid && p.pid > 0).map(|p| p.pid).collect();
            for pid in pids {
                m.kill_pid(now, pid, rbproc::EXIT_REASON_OTHER, "killUid");
            }
        });
        Ok(())
    }
    fn kill_uid_for_permission_change(&self, app_id: i32, user_id: i32, reason: &str) -> rbbinder::Result<()> {
        self.kill_uid(app_id, user_id, reason)
    }
    fn kill_processes_below_foreground(&self, reason: &str) -> rbbinder::Result<bool> {
        self.system_only("killProcessesBelowForeground()")?;
        Ok(self.core.kill_processes_below_foreground(reason) > 0)
    }
    fn kill_package_dependents(&self, p: &str, u: i32) -> rbbinder::Result<()> {
        self.core.kill_package_dependents(p, u);
        Ok(())
    }
    fn kill_processes_when_imperceptible(&self, _pids: &[i32], _r: &str) -> rbbinder::Result<()> {
        Ok(())
    }
    fn crash_application_with_type(&self, uid: i32, initial_pid: i32, package_name: &str, user_id: i32, message: &str, force: bool, type_id: i32) -> rbbinder::Result<()> {
        self.crash_application_with_type_with_extras(uid, initial_pid, package_name, user_id, message, force, type_id, &Bundle::new())
    }
    fn crash_application_with_type_with_extras(&self, uid: i32, _pid: i32, _pkg: &str, _user: i32, message: &str, _force: bool, type_id: i32, extras: &Bundle) -> rbbinder::Result<()> {
        self.system_only("crashApplication()")?;
        let _ = extras;
        let m = message.to_string();
        self.core.with_pm(|mgr, now| {
            let procs: Vec<(rbproc::ProcId, rbproc::ThreadHandle)> =
                mgr.all_processes().filter(|p| p.uid == uid && p.thread.is_some()).map(|p| (p.id, p.thread.unwrap())).collect();
            for (id, _) in procs {
                mgr.app_crashed(now, id, &m, &format!("crashApplication type {type_id}"));
            }
        });
        Ok(())
    }

    // ---- neutral answers ----
    fn is_user_a_monkey(&self) -> rbbinder::Result<bool> {
        Ok(false)
    }
    fn set_user_is_monkey(&self, _m: bool) -> rbbinder::Result<()> {
        Ok(())
    }
    fn is_top_activity_immersive(&self) -> rbbinder::Result<bool> {
        Ok(false)
    }
    fn get_current_user_id(&self) -> rbbinder::Result<i32> {
        Ok(0)
    }
    fn get_running_user_ids(&self) -> rbbinder::Result<Vec<i32>> {
        Ok(vec![0])
    }
    fn is_user_running(&self, userid: i32, _flags: i32) -> rbbinder::Result<bool> {
        Ok(self.core.host.perms.is_user_running(userid))
    }
    fn handle_incoming_user(&self, calling_pid: i32, calling_uid: i32, user_id: i32, allow_all: bool, _require_full: bool, name: &str, _p: &str) -> rbbinder::Result<i32> {
        st(self.core.handle_incoming_user(Caller { pid: calling_pid, uid: calling_uid }, user_id, allow_all, name))
    }
    fn get_process_limit(&self) -> rbbinder::Result<i32> {
        Ok(-1)
    }
    fn set_process_limit(&self, _m: i32) -> rbbinder::Result<()> {
        self.require("android.permission.SET_PROCESS_LIMIT", "setProcessLimit()")
    }
    fn get_running_external_applications(&self) -> rbbinder::Result<Vec<rbabi_app::ApplicationInfo>> {
        Ok(Vec::new())
    }
    fn get_memory_trim_level(&self) -> rbbinder::Result<i32> {
        Ok(0)
    }
    fn is_app_freezer_supported(&self) -> rbbinder::Result<bool> {
        Ok(true)
    }
    fn is_app_freezer_enabled(&self) -> rbbinder::Result<bool> {
        Ok(true)
    }
    fn enable_app_freezer(&self, _e: bool) -> rbbinder::Result<bool> {
        self.system_only("enableAppFreezer()")?;
        Ok(true)
    }
    fn enable_fgs_notification_rate_limit(&self, _e: bool) -> rbbinder::Result<bool> {
        Ok(false)
    }
    fn is_background_restricted(&self, package_name: &str) -> rbbinder::Result<bool> {
        Ok(self.core.host.perms.background_restricted(who().uid, package_name))
    }
    fn is_process_frozen(&self, pid: i32) -> rbbinder::Result<bool> {
        Ok(self.core.with_pm(|m, _| m.process_by_pid(pid).and_then(|p| m.process(p)).map(|p| p.freezer.frozen).unwrap_or(false)))
    }
    fn get_background_restriction_exemption_reason(&self, _uid: i32) -> rbbinder::Result<i32> {
        Ok(-1) // PowerExemptionManager.REASON_DENIED
    }
    fn get_package_process_state(&self, package_name: &str, _p: &str) -> rbbinder::Result<i32> {
        Ok(self.core.with_pm(|m, _| {
            m.all_processes()
                .filter(|p| p.packages.contains(package_name))
                .map(|p| p.state.set_proc_state)
                .min()
                .unwrap_or(rbproc::PROCESS_STATE_NONEXISTENT)
        }))
    }
    fn background_allowlist_uid(&self, uid: i32) -> rbbinder::Result<()> {
        self.system_only("backgroundAllowlistUid()")?;
        self.core.with_pm(|m, now| m.set_uid_allowlisted(now, uid, true));
        Ok(())
    }
    fn set_has_top_ui(&self, _has: bool) -> rbbinder::Result<()> {
        Ok(())
    }
    fn set_render_thread(&self, _tid: i32) -> rbbinder::Result<()> {
        Ok(())
    }
    fn set_persistent_vr_thread(&self, _tid: i32) -> rbbinder::Result<()> {
        Ok(())
    }
    fn set_process_important(&self, _t: &SpIBinder, _pid: i32, _fg: bool, _r: &str) -> rbbinder::Result<()> {
        Ok(())
    }
    fn set_process_memory_trim_level(&self, _p: &str, _u: i32, _l: i32) -> rbbinder::Result<bool> {
        self.system_only("setProcessMemoryTrimLevel()")?;
        Ok(false)
    }
    fn set_debug_app(&self, _p: &str, _w: bool, _persistent: bool) -> rbbinder::Result<()> {
        self.require("android.permission.SET_DEBUG_APP", "setDebugApp()")
    }
    fn set_agent_app(&self, _p: &str, _a: Option<&str>) -> rbbinder::Result<()> {
        self.require("android.permission.SET_DEBUG_APP", "setAgentApp()")
    }
    fn set_always_finish(&self, _e: bool) -> rbbinder::Result<()> {
        self.require("android.permission.SET_ALWAYS_FINISH", "setAlwaysFinish()")
    }
    fn signal_persistent_processes(&self, _s: i32) -> rbbinder::Result<()> {
        self.require("android.permission.SIGNAL_PERSISTENT_PROCESSES", "signalPersistentProcesses()")
    }
    fn show_waiting_for_debugger(&self, _w: &SpIBinder, _waiting: bool) -> rbbinder::Result<()> {
        Ok(())
    }
    fn set_activity_controller(&self, _w: &SpIBinder, _m: bool) -> rbbinder::Result<()> {
        self.require("android.permission.SET_ACTIVITY_WATCHER", "setActivityController()")
    }
    fn register_strict_mode_callback(&self, _b: &SpIBinder) -> rbbinder::Result<()> {
        Ok(())
    }
    fn register_user_switch_observer(&self, _o: &SpIBinder, _n: &str) -> rbbinder::Result<()> {
        Ok(())
    }
    fn unregister_user_switch_observer(&self, _o: &SpIBinder) -> rbbinder::Result<()> {
        Ok(())
    }
    fn register_foreground_service_observer(&self, _c: &SpIBinder) -> rbbinder::Result<bool> {
        Ok(false)
    }
    fn register_uid_frozen_state_changed_callback(&self, _c: &SpIBinder) -> rbbinder::Result<()> {
        Ok(())
    }
    fn unregister_uid_frozen_state_changed_callback(&self, _c: &SpIBinder) -> rbbinder::Result<()> {
        Ok(())
    }
    fn get_uid_frozen_state(&self, uids: &[i32]) -> rbbinder::Result<Vec<i32>> {
        Ok(vec![2; uids.len()]) // UID_FROZEN_STATE_UNFROZEN
    }
    fn close_system_dialogs(&self, _reason: &str) -> rbbinder::Result<()> {
        Ok(())
    }
    fn add_package_dependency(&self, p: &str) -> rbbinder::Result<()> {
        self.core.add_package_dependency(rbbinder::calling_pid(), p);
        Ok(())
    }
    fn get_life_monitor(&self) -> rbbinder::Result<std::os::fd::OwnedFd> {
        Err(Status::unsupported("IActivityManager.getLifeMonitor"))
    }
    fn app_not_responding(&self, _reason: &str) -> rbbinder::Result<()> {
        Ok(())
    }
    fn set_process_state_summary(&self, _s: &[u8]) -> rbbinder::Result<()> {
        Ok(())
    }
    fn add_start_info_timestamp(&self, _k: i32, _t: i64, _u: i32) -> rbbinder::Result<()> {
        Ok(())
    }
    fn report_start_info_view_timestamps(&self, _a: i64, _b: i64) -> rbbinder::Result<()> {
        Ok(())
    }
    fn report_optimization_info(&self, _a: &SpIBinder, _f: &str, _r: &str) -> rbbinder::Result<()> {
        Ok(())
    }
    fn wait_for_network_state_update(&self, _s: i64) -> rbbinder::Result<()> {
        Ok(())
    }
    fn notify_cleartext_network(&self, _u: i32, _p: &[u8]) -> rbbinder::Result<()> {
        Ok(())
    }
    fn schedule_application_info_changed(&self, _p: &[String], _u: i32) -> rbbinder::Result<()> {
        Ok(())
    }
    fn is_vr_mode_package_enabled(&self, _p: &ComponentName) -> rbbinder::Result<bool> {
        Ok(false)
    }
    fn get_delegated_shell_permissions(&self) -> rbbinder::Result<Vec<String>> {
        Ok(Vec::new())
    }
    fn reset_app_errors(&self) -> rbbinder::Result<()> {
        Ok(())
    }

    // ---- URI permissions (not modelled: the grants table belongs to a UriGrantsManager adapter) ----
    fn check_uri_permission(&self, _uri: &rbabi_intent::Uri, pid: i32, uid: i32, _mode: i32, _user: i32, _t: &SpIBinder) -> rbbinder::Result<i32> {
        Ok(if uid == 0 || uid == rbproc::SYSTEM_UID || pid == std::process::id() as i32 { 0 } else { -1 })
    }
    fn check_content_uri_permission_full(&self, _uri: &rbabi_intent::Uri, _pid: i32, uid: i32, _mode: i32, _user: i32) -> rbbinder::Result<i32> {
        Ok(if uid == 0 || uid == rbproc::SYSTEM_UID { 0 } else { -1 })
    }
    fn check_uri_permissions(&self, uris: &[rbabi_intent::Uri], _pid: i32, uid: i32, _mode: i32, _user: i32, _t: &SpIBinder) -> rbbinder::Result<Vec<i32>> {
        Ok(vec![if uid == 0 || uid == rbproc::SYSTEM_UID { 0 } else { -1 }; uris.len()])
    }
    fn grant_uri_permission(&self, _c: &SpIBinder, _t: &str, _u: &rbabi_intent::Uri, _m: i32, _user: i32) -> rbbinder::Result<()> {
        Ok(())
    }
    fn revoke_uri_permission(&self, _c: &SpIBinder, _t: &str, _u: &rbabi_intent::Uri, _m: i32, _user: i32) -> rbbinder::Result<()> {
        Ok(())
    }

    // ---- task-side hooks the task manager owns: neutral values ----
    fn get_task_for_activity(&self, _t: &SpIBinder, _only_root: bool) -> rbbinder::Result<i32> {
        Ok(-1)
    }
    fn move_activity_task_to_back(&self, _t: &SpIBinder, _non_root: bool) -> rbbinder::Result<bool> {
        Ok(false)
    }
    fn is_in_lock_task_mode(&self) -> rbbinder::Result<bool> {
        Ok(false)
    }
    fn get_lock_task_mode_state(&self) -> rbbinder::Result<i32> {
        Ok(0)
    }
    fn is_top_of_task(&self, _t: &SpIBinder) -> rbbinder::Result<bool> {
        Ok(false)
    }
    fn get_launched_from_uid(&self, _t: &SpIBinder) -> rbbinder::Result<i32> {
        Ok(-1)
    }
    fn get_launched_from_package(&self, _t: &SpIBinder) -> rbbinder::Result<String> {
        Err(Status::Transport(UNEXPECTED_NULL))
    }
    fn register_task_stack_listener(&self, _l: &SpIBinder) -> rbbinder::Result<()> {
        Ok(())
    }
    fn unregister_task_stack_listener(&self, _l: &SpIBinder) -> rbbinder::Result<()> {
        Ok(())
    }
}

// ---- the registered object ------------------------------------------------------------------------------------

enum HErr {
    Transport(StatusT),
    Exc(ServiceException),
}

impl From<StatusT> for HErr {
    fn from(s: StatusT) -> Self {
        HErr::Transport(s)
    }
}

impl From<ServiceException> for HErr {
    fn from(e: ServiceException) -> Self {
        HErr::Exc(e)
    }
}

type HResult = Result<(), HErr>;

/// The `activity` service object.
pub struct AmBinder {
    stub: ActivityManagerStub<AmService>,
}

impl AmBinder {
    pub fn new(core: Arc<Core>) -> AmBinder {
        AmBinder { stub: ActivityManagerStub::new(AmService { core }) }
    }

    pub fn core(&self) -> &Arc<Core> {
        &self.stub.inner().core
    }

    pub fn into_binder(self) -> SpIBinder {
        SpIBinder::new_local(self)
    }

    fn run(&self, data: &mut Parcel, reply: &mut Parcel, flags: u32, f: impl FnOnce(&AmService, &mut Parcel, &mut Parcel) -> HResult) -> StatusT {
        let oneway = flags & FLAG_ONEWAY != 0;
        if !data.enforce_interface(DESCRIPTOR) {
            return rbaidl::rt::wrong_interface(reply, oneway);
        }
        let mut out = Parcel::new();
        match f(self.stub.inner(), data, &mut out) {
            Ok(()) => {
                if !oneway {
                    *reply = out;
                }
                OK
            }
            Err(HErr::Transport(s)) => {
                // a by-hand decoder refused the request: say so (the client only sees BAD_VALUE / IllegalArgumentException in BinderProxy.transactNative)
                eprintln!("rbsvc-am: request from pid {} uid {} could not be decoded: status {s} ({:?}) (data {} bytes, {} object(s))", calling_pid(), calling_uid(), rbabi_intent::last_error(), data.data_size(), data.object_count());
                s
            }
            Err(HErr::Exc(e)) => {
                if !oneway {
                    exception_reply(reply, &e);
                }
                OK
            }
        }
    }

    /// The by-hand methods. Returns `None` for a code that is not one of them.
    fn hand(&self, c: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> Option<StatusT> {
        use code::*;
        Some(match c {
            BROADCAST_INTENT => self.run(data, reply, flags, |s, d, r| {
                let call = calls::read_broadcast_intent(d)?;
                let v = s.core.broadcast_intent(&call, who())?;
                r.write_no_exception();
                r.write_i32(v);
                Ok(())
            }),
            BROADCAST_INTENT_WITH_FEATURE => self.run(data, reply, flags, |s, d, r| {
                let call = calls::read_broadcast_intent_with_feature(d)?;
                let v = s.core.broadcast_intent(&call, who())?;
                r.write_no_exception();
                r.write_i32(v);
                Ok(())
            }),
            START_SERVICE => self.run(data, reply, flags, |s, d, r| {
                let call = calls::read_start_service(d)?;
                let Some(intent) = call.service.clone() else {
                    return Err(HErr::Exc(plain(Status::null_pointer("service is null"))));
                };
                let res = s.core.start_service(
                    call.caller.as_ref(),
                    intent,
                    call.resolved_type.clone().and_then(|t| opt(&t)),
                    call.require_foreground,
                    call.calling_package.as_deref().unwrap_or(""),
                    call.user_id,
                    who(),
                )?;
                r.write_no_exception();
                write_typed_object(r, res.component().as_ref());
                Ok(())
            }),
            STOP_SERVICE => self.run(data, reply, flags, |s, d, r| {
                let (caller, intent, ty, user) = calls::read_stop_service(d)?;
                let Some(intent) = intent else {
                    return Err(HErr::Exc(plain(Status::null_pointer("service is null"))));
                };
                let v = s.core.stop_service(caller.as_ref(), intent, ty.and_then(|t| opt(&t)), user, who())?;
                r.write_no_exception();
                r.write_i32(v);
                Ok(())
            }),
            REGISTER_RECEIVER | REGISTER_RECEIVER_WITH_FEATURE => self.run(data, reply, flags, |s, d, r| {
                let call = if c == REGISTER_RECEIVER { calls::read_register_receiver(d)? } else { calls::read_register_receiver_with_feature(d)? };
                let filter = call.filter.clone().unwrap_or_default();
                let res = s.core.register_receiver(
                    call.caller.as_ref(),
                    call.caller_package.as_deref().unwrap_or(""),
                    call.calling_feature_id.clone(),
                    call.receiver_id.clone(),
                    call.receiver.as_ref(),
                    &filter,
                    call.required_permission.clone(),
                    call.user_id,
                    call.flags,
                    who(),
                )?;
                r.write_no_exception();
                write_typed_object(r, res.as_ref());
                Ok(())
            }),
            FINISH_RECEIVER => self.run(data, reply, flags, |s, d, _r| {
                let call = calls::read_finish_receiver(d)?;
                s.core.finish_receiver(&call);
                Ok(())
            }),
            BIND_SERVICE | BIND_SERVICE_INSTANCE => self.run(data, reply, flags, |s, d, r| {
                let call = if c == BIND_SERVICE { calls::read_bind_service(d)? } else { calls::read_bind_service_instance(d)? };
                let (Some(intent), Some(conn)) = (call.service.clone(), call.connection.as_ref()) else {
                    return Err(HErr::Exc(plain(Status::null_pointer("service/connection is null"))));
                };
                let v = s.core.bind_service(
                    call.caller.as_ref(),
                    call.token.as_ref(),
                    intent,
                    call.resolved_type.clone().and_then(|t| opt(&t)),
                    conn,
                    call.flags,
                    call.instance_name.clone().and_then(|t| opt(&t)),
                    call.calling_package.as_deref().unwrap_or(""),
                    call.user_id,
                    who(),
                )?;
                r.write_no_exception();
                r.write_i32(v);
                Ok(())
            }),
            PUBLISH_SERVICE => self.run(data, reply, flags, |s, d, r| {
                let (tok, bind, svc) = calls::read_publish_service(d)?;
                let (Some(tok), Some(bind)) = (tok, bind) else {
                    return Err(HErr::Exc(plain(Status::illegal_argument("Invalid service token"))));
                };
                s.core.publish_service(&tok, &bind, svc.as_ref(), who())?;
                r.write_no_exception();
                Ok(())
            }),
            GET_RUNNING_APP_PROCESSES => self.run(data, reply, flags, |s, _d, r| {
                calls::write_list_reply(r, &s.core.running_app_processes(who()));
                Ok(())
            }),
            HANDLE_APPLICATION_CRASH => self.run(data, reply, flags, |s, d, r| {
                let (app, crash) = calls::read_handle_application_crash(d)?;
                let crash = crash.unwrap_or_default();
                eprintln!("rbsvc-am: application crash pid={} uid={}: {}", calling_pid(), calling_uid() as i32, crash.short_message());
                s.core.app_crashed(app.as_ref(), &crash.short_message(), crash.stack_trace.as_deref().unwrap_or(""));
                r.write_no_exception();
                Ok(())
            }),
            HANDLE_APPLICATION_WTF => self.run(data, reply, flags, |_s, d, r| {
                let (_app, tag, _system, crash, _pid) = calls::read_handle_application_wtf(d)?;
                eprintln!("rbsvc-am: WTF from pid={} tag={:?}: {}", calling_pid(), tag, crash.unwrap_or_default().short_message());
                r.write_no_exception();
                r.write_bool(false); // not fatal (Settings.Global.WTF_IS_FATAL off)
                Ok(())
            }),
            HANDLE_APPLICATION_STRICT_MODE_VIOLATION => self.run(data, reply, flags, |_s, d, r| {
                let _ = calls::read_handle_strict_mode_violation(d)?;
                r.write_no_exception();
                Ok(())
            }),
            GET_CONTENT_PROVIDER => self.run(data, reply, flags, |s, d, r| {
                let call = calls::read_get_content_provider(d)?;
                let h = s.core.get_content_provider(
                    call.caller.as_ref(),
                    call.calling_package.as_deref().unwrap_or(""),
                    call.name.as_deref().unwrap_or(""),
                    call.user_id,
                    call.stable,
                    who(),
                )?;
                calls::write_holder_reply(r, h.as_ref());
                Ok(())
            }),
            GET_CONTENT_PROVIDER_EXTERNAL => self.run(data, reply, flags, |s, d, r| {
                let (name, user, token, _tag) = calls::read_get_content_provider_external(d)?;
                let Some(token) = token else {
                    return Err(HErr::Exc(plain(Status::null_pointer("token is null"))));
                };
                let h = s.core.get_content_provider_external(name.as_deref().unwrap_or(""), user, &token, who())?;
                calls::write_holder_reply(r, h.as_ref());
                Ok(())
            }),
            PUBLISH_CONTENT_PROVIDERS => self.run(data, reply, flags, |s, d, r| {
                let (caller, holders) = calls::read_publish_content_providers(d)?;
                s.core.publish_content_providers(caller.as_ref(), holders, who())?;
                r.write_no_exception();
                Ok(())
            }),
            SET_SERVICE_FOREGROUND => self.run(data, reply, flags, |s, d, r| {
                let start = d.data_position();
                let call = calls::read_set_service_foreground(d)?;
                let Some(tok) = call.token.as_ref() else {
                    return Err(HErr::Exc(plain(Status::illegal_argument("Invalid service token"))));
                };
                // keep the request (with its binder objects) for the consumer that posts the notification (`ProcessEventsSink::foreground_notification`)
                let end = d.data_size();
                let mut copy = rbbinder::Parcel::new();
                let parcel = (copy.append_from(d, start, end - start).is_ok()).then(|| crate::traits::ParcelRef(std::sync::Arc::new(std::sync::Mutex::new(copy))));
                s.core.set_service_foreground(
                    tok,
                    call.id,
                    call.notification_bytes.map(|b| NotificationBlob(b, parcel)),
                    call.flags,
                    call.foreground_service_type,
                )?;
                r.write_no_exception();
                Ok(())
            }),
            GET_MEMORY_INFO => self.run(data, reply, flags, |_s, _d, r| {
                calls::write_out_reply(r, &memory_info());
                Ok(())
            }),
            GET_PROCESSES_IN_ERROR_STATE => self.run(data, reply, flags, |s, _d, r| {
                calls::write_list_reply(r, &s.core.processes_in_error_state(who()));
                Ok(())
            }),
            GET_SERVICES => self.run(data, reply, flags, |s, d, r| {
                let (max, _flags) = calls::read_get_services(d)?;
                calls::write_list_reply(r, &s.core.running_services(who(), max));
                Ok(())
            }),
            GET_PROCESS_MEMORY_INFO => self.run(data, reply, flags, |_s, d, r| {
                let pids = calls::read_get_process_memory_info(d)?;
                let v: Vec<am::DebugMemoryInfo> = pids.iter().map(|p| process_memory_info(*p)).collect();
                calls::write_list_reply(r, &v);
                Ok(())
            }),
            GET_MY_MEMORY_STATE => self.run(data, reply, flags, |s, _d, r| {
                calls::write_out_reply(r, &s.core.my_memory_state(who()));
                Ok(())
            }),
            // task manager territory and subsystems that are not modelled: neutral answers
            GET_TASKS | GET_RUNNING_SERVICE_CONNECTIONS | GET_ALL_ROOT_TASK_INFOS => self.run(data, reply, flags, |_s, _d, r| {
                calls::write_list_reply::<am::WaitResult>(r, &[]);
                Ok(())
            }),
            GET_RECENT_TASKS | GET_HISTORICAL_PROCESS_START_REASONS | GET_HISTORICAL_PROCESS_EXIT_REASONS
            | QUERY_INTENT_COMPONENTS_FOR_INTENT_SENDER => self.run(data, reply, flags, |_s, _d, r| {
                calls::write_empty_slice_reply(r);
                Ok(())
            }),
            GET_FOCUSED_ROOT_TASK_INFO | GET_INFO_FOR_INTENT_SENDER => self.run(data, reply, flags, |_s, _d, r| {
                r.write_no_exception();
                r.write_i32(0); // null parcelable
                Ok(())
            }),
            NOTE_WAKEUP_ALARM | NOTE_ALARM_START | NOTE_ALARM_FINISH | SET_ACTIVITY_LOCUS_CONTEXT => {
                self.run(data, reply, flags, |_s, _d, r| {
                    r.write_no_exception();
                    Ok(())
                })
            }
            GET_CURRENT_USER => self.run(data, reply, flags, |_s, _d, r| {
                r.write_no_exception();
                write_typed_object(r, Some(&am::UserInfo::system_user()));
                Ok(())
            }),
            _ => return None,
        })
    }
}

impl Remotable for AmBinder {
    fn descriptor(&self) -> String {
        DESCRIPTOR.to_string()
    }
    fn on_transact(&self, c: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        if (rbbinder::FIRST_CALL_TRANSACTION..=rbbinder::binder::LAST_CALL_TRANSACTION).contains(&c) {
            // another crate answers this code (PendingIntent / URI grant methods): `hooks::CodeHandler`
            if let Some(h) = self.core().handler_for(c) {
                if !data.enforce_interface(DESCRIPTOR) {
                    return rbaidl::rt::wrong_interface(reply, flags & FLAG_ONEWAY != 0);
                }
                return h.transact(c, data, reply, flags);
            }
            if let Some(s) = self.hand(c, data, reply, flags) {
                return s;
            }
        }
        self.stub.on_transact(c, data, reply, flags)
    }
}

// ---- system memory answers ---------------------------------------------------------------------------------------------

fn meminfo_kb(key: &str) -> i64 {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|s| {
            s.lines().find(|l| l.starts_with(key)).and_then(|l| l.split_whitespace().nth(1).and_then(|n| n.parse::<i64>().ok()))
        })
        .unwrap_or(0)
}

/// `ActivityManager.MemoryInfo` from `/proc/meminfo` (`threshold` = 1/16 of the total, as a simple low-memory line).
pub fn memory_info() -> am::MemoryInfo {
    let total = meminfo_kb("MemTotal:") * 1024;
    let avail = meminfo_kb("MemAvailable:") * 1024;
    let free = meminfo_kb("MemFree:") * 1024;
    let threshold = total / 16;
    am::MemoryInfo {
        advertised_mem: total,
        avail_mem: avail,
        free_mem: free,
        total_mem: total,
        threshold,
        low_memory: avail < threshold,
        hidden_app_threshold: threshold * 3 / 2,
        secondary_server_threshold: threshold * 5 / 4,
        visible_app_threshold: threshold / 2,
        foreground_app_threshold: threshold / 4,
    }
}

/// `Debug.MemoryInfo` of a pid: resident set from `/proc/<pid>/statm` as native PSS (best effort; a full breakdown
/// needs `smaps`, which the app's own `Debug.getMemoryInfo` provides).
pub fn process_memory_info(pid: i32) -> am::DebugMemoryInfo {
    let mut m = am::DebugMemoryInfo::default();
    if let Ok(s) = std::fs::read_to_string(format!("/proc/{pid}/statm")) {
        if let Some(rss_pages) = s.split_whitespace().nth(1).and_then(|n| n.parse::<i32>().ok()) {
            m.native[0] = rss_pages * 4; // pss (KB)
            m.native[2] = rss_pages * 4; // rss
        }
    }
    m
}
