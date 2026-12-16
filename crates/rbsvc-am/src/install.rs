//! Registration with the service manager, and the small services `ActivityManagerService.setSystemProcess` registers
//! next to `activity`: `permission` (`IPermissionController`), `processinfo` (`IProcessInfoService`) and the dump-only
//! binders `meminfo`, `gfxinfo`, `dbinfo`, `cpuinfo`, `cacheinfo`, `procstats` (nothing calls them but `dumpsys`).

use std::sync::Arc;

use rbbinder::status::*;
use std::result::Result;
use rbbinder::{Parcel, Remotable, SpIBinder, Status};

use crate::core::Core;
use crate::service::AmBinder;

const DUMP_PRIORITY_CRITICAL: i32 = 1 << 0;
const DUMP_PRIORITY_HIGH: i32 = 1 << 1;
const DUMP_PRIORITY_NORMAL: i32 = 1 << 2;
const DUMP_PRIORITY_DEFAULT: i32 = 1 << 3;
const DUMP_FLAG_PROTO: i32 = 1 << 4;

const ADD_SERVICE: u32 = 5;

fn add_service(cm: &SpIBinder, name: &str, service: &SpIBinder, allow_isolated: bool, dump_priority: i32) -> Result<(), String> {
    let mut d = Parcel::new();
    d.write_interface_token("android.os.IServiceManager");
    d.write_str16(name);
    d.write_strong_binder(Some(service));
    d.write_bool(allow_isolated);
    d.write_i32(dump_priority);
    let mut r = cm.transact(ADD_SERVICE, &d, 0).map_err(|s| format!("addService({name}): transport {s}"))?;
    Status::read_header(&mut r).map_err(|e| format!("addService({name}): {e}"))
}

/// A binder that only answers `dump`/ping (the framework's `Binder` subclasses with a `dump` override).
pub struct DumpOnly {
    pub descriptor: &'static str,
    pub text: Arc<dyn Fn() -> String + Send + Sync>,
}

impl Remotable for DumpOnly {
    fn descriptor(&self) -> String {
        self.descriptor.to_string()
    }
    fn on_transact(&self, code: u32, _data: &mut Parcel, _reply: &mut Parcel, _flags: u32) -> StatusT {
        if code == rbbinder::binder::DUMP_TRANSACTION {
            let _ = (self.text)();
            return OK;
        }
        UNKNOWN_TRANSACTION
    }
}

/// `IProcessInfoService`.
pub struct ProcessInfoService {
    core: Arc<Core>,
}

const PROCESS_INFO_DESCRIPTOR: &str = "android.os.IProcessInfoService";

impl Remotable for ProcessInfoService {
    fn descriptor(&self) -> String {
        PROCESS_INFO_DESCRIPTOR.to_string()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if !(1..=2).contains(&code) {
            return UNKNOWN_TRANSACTION;
        }
        if !data.enforce_interface(PROCESS_INFO_DESCRIPTOR) {
            return rbaidl::rt::wrong_interface(reply, false);
        }
        let Ok(Some(pids)) = data.read_i32_array() else { return BAD_VALUE };
        // `out int[] states` (and `scores`): the client sends only their length
        for _ in 0..(if code == 1 { 1 } else { 2 }) {
            if data.read_i32().is_err() {
                return BAD_VALUE;
            }
        }
        let (mut states, mut scores) = (Vec::new(), Vec::new());
        self.core.with_pm(|m, _| {
            for &pid in &pids {
                match m.process_by_pid(pid).and_then(|p| m.process(p)) {
                    Some(p) => {
                        states.push(p.state.set_proc_state);
                        scores.push(p.state.set_adj);
                    }
                    None => {
                        states.push(rbproc::PROCESS_STATE_NONEXISTENT);
                        scores.push(rbproc::INVALID_ADJ);
                    }
                }
            }
        });
        reply.write_no_exception();
        reply.write_i32_array(Some(&states));
        if code == 2 {
            reply.write_i32_array(Some(&scores));
        }
        OK
    }
}

/// `IPermissionController` (`PermissionController` of `ActivityManagerService`): used by native code
/// (`checkPermission` in libbinder).
pub struct PermissionController {
    core: Arc<Core>,
}

const PERMISSION_DESCRIPTOR: &str = "android.os.IPermissionController";

impl Remotable for PermissionController {
    fn descriptor(&self) -> String {
        PERMISSION_DESCRIPTOR.to_string()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if !(1..=5).contains(&code) {
            return UNKNOWN_TRANSACTION;
        }
        if !data.enforce_interface(PERMISSION_DESCRIPTOR) {
            return rbaidl::rt::wrong_interface(reply, false);
        }
        match code {
            1 => {
                let (Ok(p), Ok(pid), Ok(uid)) = (data.read_str16(), data.read_i32(), data.read_i32()) else { return BAD_VALUE };
                reply.write_no_exception();
                reply.write_bool(self.core.check_permission(&p, pid, uid));
            }
            2 => {
                // noteOp(String op, int uid, String packageName): AppOps are rbperm's; MODE_ALLOWED
                reply.write_no_exception();
                reply.write_i32(0);
            }
            3 => {
                let Ok(uid) = data.read_i32() else { return BAD_VALUE };
                let pk = self.core.host.packages.packages_for_uid(uid);
                reply.write_no_exception();
                let v: Vec<Option<String>> = pk.into_iter().map(Some).collect();
                reply.write_string_array(Some(&v));
            }
            4 => {
                // isRuntimePermission needs the permission table (rbperm): not dangerous
                reply.write_no_exception();
                reply.write_bool(false);
            }
            _ => {
                let (Ok(pkg), Ok(_flags)) = (data.read_str16(), data.read_i32()) else { return BAD_VALUE };
                let uid = self.core.host.packages.application_info(&pkg, 0).map(|a| a.uid).unwrap_or(-1);
                reply.write_no_exception();
                reply.write_i32(uid);
            }
        }
        OK
    }
}

/// What [`install`] registered.
pub struct Installed {
    pub activity: SpIBinder,
    pub names: Vec<String>,
}

/// Registers `activity` and its companions with the service manager behind `cm`
/// (`ActivityManagerService.setSystemProcess`).
pub fn install(cm: &SpIBinder, core: Arc<Core>) -> Result<Installed, String> {
    let activity = AmBinder::new(core.clone()).into_binder();
    let mut names = Vec::new();
    add_service(cm, "activity", &activity, true, DUMP_PRIORITY_CRITICAL | DUMP_PRIORITY_NORMAL | DUMP_FLAG_PROTO)?;
    names.push("activity".to_string());
    let permission = SpIBinder::new_local(PermissionController { core: core.clone() });
    let processinfo = SpIBinder::new_local(ProcessInfoService { core: core.clone() });
    add_service(cm, "permission", &permission, false, DUMP_PRIORITY_DEFAULT)?;
    add_service(cm, "processinfo", &processinfo, false, DUMP_PRIORITY_DEFAULT)?;
    names.push("permission".into());
    names.push("processinfo".into());
    for (name, desc, prio) in [
        ("meminfo", "android.app.MemBinder", DUMP_PRIORITY_HIGH),
        ("gfxinfo", "android.app.GraphicsBinder", DUMP_PRIORITY_DEFAULT),
        ("dbinfo", "android.app.DbBinder", DUMP_PRIORITY_DEFAULT),
        ("cpuinfo", "android.app.CpuBinder", DUMP_PRIORITY_DEFAULT),
        ("cacheinfo", "android.app.CacheBinder", DUMP_PRIORITY_DEFAULT),
    ] {
        let c = core.clone();
        let b = SpIBinder::new_local(DumpOnly {
            descriptor: desc,
            text: Arc::new(move || {
                let n = c.with_pm(|m, _| m.all_processes().count());
                format!("{name}: {n} processes\n")
            }),
        });
        add_service(cm, name, &b, false, prio)?;
        names.push(name.to_string());
    }
    Ok(Installed { activity, names })
}
