//! `IPermissionChecker`, `IPermissionController` ("permission"), `ILegacyPermissionManager` and `install(...)`.

mod common;
use common::*;

use rbabi_perm::AttributionSourceState;
use rbbinder::status::*;
use rbbinder::{Parcel, SpIBinder, Status};
use rbifaces::r#gen::android::os::i_permission_controller::{IPermissionController, PermissionControllerProxy};
use rbifaces::r#gen::android::permission::i_permission_manager::IPermissionManager;
use rbifaces::r#gen::android::permission::i_legacy_permission_manager::{ILegacyPermissionManager, LegacyPermissionManagerProxy};
use rbifaces::r#gen::com::android::internal::app::i_app_ops_service::{AppOpsServiceProxy, IAppOpsService};
use rbperm::Caller;
use rbsvc_perm::callbacks::sink::Recorder;
use rbsvc_perm::client::{AppOpsClient, PermissionCheckerClient, PermissionManagerClient};

const A: &str = "com.app1";
const B: &str = "com.app2";
const UA: i32 = 10_001;
const UB: i32 = 10_002;

const GRANTED: i32 = 0;
const SOFT: i32 = 1;
const HARD: i32 = 2;

struct Fx {
    h: H,
    chk: PermissionCheckerClient,
    ao: AppOpsServiceProxy,
    aoc: AppOpsClient,
    pmc: PermissionManagerClient,
    camera: i32,
    mic: i32,
}

fn fx() -> Fx {
    let h = harness();
    h.install(app(A, UA, 34, &[CAMERA, MIC, INTERNET, "android.permission.READ_PHONE_STATE"]));
    h.install(app(B, UB, 34, &[CAMERA]));
    let chk = PermissionCheckerClient(h.faces.permission_checker.clone());
    let ao = AppOpsServiceProxy::new(h.faces.appops.clone());
    let aoc = AppOpsClient(h.faces.appops.clone());
    let pmc = PermissionManagerClient(h.faces.permissionmgr.clone());
    let (camera, mic) = (h.op("android:camera"), h.op("android:record_audio"));
    Fx { h, chk, ao, aoc, pmc, camera, mic }
}

impl Fx {
    fn grant(&self, pkg: &str, perm: &str) {
        self.h.svc.with_rbperm(|rb| rb.grant_runtime_permission(Caller::system(self.h.svc.my_pid()), pkg, perm, 0)).unwrap();
    }
    fn src(&self, uid: i32, pkg: &str) -> AttributionSourceState {
        AttributionSourceState { uid, package_name: Some(pkg.into()), next: Some(vec![]), ..Default::default() }
    }
}

#[test]
fn check_permission_preflight_data_delivery_and_denials() {
    let f = fx();
    let s = f.src(UA, A);
    let check = |perm: &str, delivery: bool, start: bool| as_app(UA, || f.chk.check_permission(perm, &s, Some("m"), delivery, start, false, -1)).unwrap();
    assert_eq!(check(CAMERA, false, false), HARD, "not granted");
    f.grant(A, CAMERA);
    assert_eq!(check(CAMERA, false, false), GRANTED);
    assert!(as_sys(|| f.aoc.get_ops_for_package(UA, A, Some(&[f.camera]))).unwrap().is_none(), "a preflight records nothing");
    f.h.clock.ms_advance(500);
    assert_eq!(check(CAMERA, true, false), GRANTED);
    let ops = as_sys(|| f.aoc.get_ops_for_package(UA, A, Some(&[f.camera]))).unwrap().unwrap();
    let ev = &ops[0].ops[0].attributed[0].1.access_events.as_ref().unwrap()[0];
    assert_eq!(ev.1.note_time, 1_700_000_000_500, "data delivery notes the op");
    // the op denies (user restriction): soft denied
    let tok = Recorder::new().binder();
    as_sys(|| f.aoc.set_user_restriction(f.camera, true, &tok, 0, None)).unwrap();
    assert_eq!(check(CAMERA, true, false), SOFT);
    assert_eq!(check(CAMERA, false, false), SOFT);
    // permission denied beats the op
    as_sys(|| rbifaces_pm(&f).revoke_runtime_permission(A, CAMERA, "default:0", 0, "")).unwrap();
    assert_eq!(check(CAMERA, true, false), HARD);
    // a normal permission and an unknown one
    assert_eq!(check(INTERNET, false, false), GRANTED);
    assert_eq!(check("no.such.PERM", false, false), HARD);
    // a null permission is a NullPointerException
    let mut d = Parcel::new();
    d.write_interface_token("android.permission.IPermissionChecker");
    d.write_string16(None);
    let mut r = f.h.faces.permission_checker.transact(1, &d, 0).unwrap();
    assert!(Status::read_header(&mut r).is_err());
}

fn rbifaces_pm(f: &Fx) -> rbifaces::r#gen::android::permission::i_permission_manager::PermissionManagerProxy {
    use rbifaces::r#gen::android::permission::i_permission_manager::PermissionManagerProxy;
    PermissionManagerProxy::new(f.h.faces.permissionmgr.clone())
}

#[test]
fn start_and_finish_data_delivery_run_the_op_until_finished() {
    let f = fx();
    f.grant(A, MIC);
    let s = f.src(UA, A);
    let r = as_app(UA, || f.chk.check_permission(MIC, &s, None, true, true, false, -1)).unwrap();
    assert_eq!(r, GRANTED);
    assert!(as_app(UA, || f.ao.is_operation_active(f.mic, UA, A)).unwrap());
    as_app(UA, || f.chk.finish_data_delivery(f.mic, &s, false)).unwrap();
    assert!(!as_app(UA, || f.ao.is_operation_active(f.mic, UA, A)).unwrap());
    // a failed start leaves nothing running (the core finishes it)
    as_sys(|| rbifaces_pm(&f).revoke_runtime_permission(A, MIC, "default:0", 0, "")).unwrap();
    let r = as_app(UA, || f.chk.check_permission(MIC, &s, None, true, true, false, -1)).unwrap();
    assert_eq!(r, HARD);
    assert!(!as_app(UA, || f.ao.is_operation_active(f.mic, UA, A)).unwrap());
}

#[test]
fn check_op_for_a_plain_op() {
    let f = fx();
    let s = f.src(UA, A);
    let vib = f.h.op("android:vibrate");
    assert_eq!(as_app(UA, || f.chk.check_op(vib, &s, "m", false, false)).unwrap(), GRANTED);
    as_sys(|| f.ao.set_mode(vib, UA, A, rbperm::appops::MODE_IGNORED)).unwrap();
    assert_eq!(as_app(UA, || f.chk.check_op(vib, &s, "m", false, false)).unwrap(), SOFT);
    as_sys(|| f.ao.set_mode(vib, UA, A, rbperm::appops::MODE_ERRORED)).unwrap();
    assert_eq!(as_app(UA, || f.chk.check_op(vib, &s, "m", true, false)).unwrap(), HARD);
}

#[test]
fn chains_need_a_registered_token_and_both_permissions() {
    let f = fx();
    f.grant(A, CAMERA);
    f.grant(B, CAMERA);
    // B proxies for A with an unregistered source: not trusted, the chain is refused
    let chain = f.src(UB, B).with_next(f.src(UA, A));
    assert_eq!(as_app(UB, || f.chk.check_permission(CAMERA, &chain, None, false, false, false, -1)).unwrap(), HARD);
    // B registers its source through the permission manager: the token it gets makes the source trusted
    let token = as_app(UB, || f.pmc.register_attribution_source(&f.src(UB, B))).unwrap().unwrap();
    let mut b_src = f.src(UB, B);
    b_src.token = Some(token.clone());
    let chain = b_src.clone().with_next(f.src(UA, A));
    assert_eq!(as_app(UB, || f.chk.check_permission(CAMERA, &chain, None, false, false, false, -1)).unwrap(), GRANTED);
    // data delivery notes both
    assert_eq!(as_app(UB, || f.chk.check_permission(CAMERA, &chain, Some("m"), true, false, false, -1)).unwrap(), GRANTED);
    assert!(as_sys(|| f.aoc.get_ops_for_package(UA, A, Some(&[f.camera]))).unwrap().is_some());
    assert!(as_sys(|| f.aoc.get_ops_for_package(UB, B, Some(&[f.camera]))).unwrap().is_some());
    // starting delivers to both and finishing stops both
    assert_eq!(as_app(UB, || f.chk.check_permission(CAMERA, &chain, None, true, true, false, -1)).unwrap(), GRANTED);
    assert!(as_app(UA, || f.ao.is_operation_active(f.camera, UA, A)).unwrap());
    assert!(as_app(UB, || f.ao.is_operation_active(f.camera, UB, B)).unwrap());
    as_app(UB, || f.chk.finish_data_delivery(f.camera, &chain, false)).unwrap();
    assert!(!as_app(UA, || f.ao.is_operation_active(f.camera, UA, A)).unwrap());
    assert!(!as_app(UB, || f.ao.is_operation_active(f.camera, UB, B)).unwrap());
    // the proxied app loses the permission: hard denied
    as_sys(|| rbifaces_pm(&f).revoke_runtime_permission(A, CAMERA, "default:0", 0, "")).unwrap();
    assert_eq!(as_app(UB, || f.chk.check_permission(CAMERA, &chain, None, false, false, false, -1)).unwrap(), HARD);
    // dropping the token un-trusts the source again
    f.grant(A, CAMERA);
    drop(token);
    drop(b_src);
    drop(chain);
    f.h.svc.read_rbperm(|rb| assert_eq!(rb.perms.registered_attribution_source_count(UB), 1, "pruned lazily"));
    assert_eq!(as_sys(|| rbifaces_pm(&f).get_registered_attribution_source_count(UB)).unwrap(), 0);
    f.h.svc.read_rbperm(|rb| assert_eq!(rb.perms.registered_attribution_source_count(UB), 0));
}

#[test]
fn the_permission_service_answers_native_daemons() {
    let f = fx();
    f.grant(A, CAMERA);
    let pc = PermissionControllerProxy::new(f.h.faces.permission.clone());
    // checkPermission(permission, pid, uid): the grant state of the uid (what cameraserver asks about its client)
    assert!(pc.check_permission(CAMERA, 5001, UA).unwrap());
    assert!(!pc.check_permission(CAMERA, 5002, UB).unwrap());
    assert!(pc.check_permission(INTERNET, 5001, UA).unwrap());
    assert!(pc.check_permission(CAMERA, 1, 1000).unwrap(), "system uid");
    assert!(!pc.check_permission(CAMERA, 1, 99999).unwrap(), "unknown uid");
    assert!(pc.is_runtime_permission(CAMERA).unwrap());
    assert!(!pc.is_runtime_permission(INTERNET).unwrap());
    assert!(!pc.is_runtime_permission("no.such").unwrap());
    assert_eq!(pc.get_packages_for_uid(UA).unwrap(), vec![A.to_string()]);
    assert_eq!(pc.get_package_uid(A, 0).unwrap(), UA);
    assert_eq!(pc.get_package_uid("com.nope", 0).unwrap(), -1);
    // noteOp(op string, uid, package): the mode, the access is recorded
    assert_eq!(as_uid(UA, 5001, || pc.note_op("android:camera", UA, A)).unwrap(), rbperm::appops::MODE_ALLOWED);
    assert!(as_sys(|| f.aoc.get_ops_for_package(UA, A, Some(&[f.camera]))).unwrap().is_some());
    assert_eq!(pc.note_op("android:no_such_op", UA, A).unwrap_err().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
}

#[test]
fn legacy_permission_manager_identifier_and_phone_number_access() {
    let f = fx();
    let lp = LegacyPermissionManagerProxy::new(f.h.faces.legacy_permission.clone());
    // an app may only ask about itself
    let e = as_app(UA, || lp.check_device_identifier_access(A, "m", "", 5001, UB)).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_SECURITY));
    let e = as_app(UA, || lp.check_device_identifier_access(B, "m", "", 5001, UA)).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_SECURITY), "package/uid mismatch");
    // by default no access
    assert_eq!(as_app(UA, || lp.check_device_identifier_access(A, "m", "", 5001, UA)).unwrap(), -1);
    // the system always has access, an app with the op allowed too
    assert_eq!(as_sys(|| lp.check_device_identifier_access("android", "m", "", SYS_PID, 1000)).unwrap(), 0);
    as_sys(|| f.ao.set_mode(f.h.op("android:read_device_identifiers"), UA, A, rbperm::appops::MODE_ALLOWED)).unwrap();
    assert_eq!(as_app(UA, || lp.check_device_identifier_access(A, "m", "", 5001, UA)).unwrap(), 0);
    // phone number: READ_PHONE_NUMBERS / READ_SMS / WRITE_SMS paths, none held
    assert_eq!(as_app(UA, || lp.check_phone_number_access(A, "m", "", 5001, UA)).unwrap(), -1);
    // the telephony default-grant calls: system / shell only, no-ops
    assert!(as_sys(|| lp.grant_default_permissions_to_enabled_carrier_apps(&[A.to_string()], 0)).is_ok());
    assert!(as_shell(|| lp.revoke_default_permissions_from_lui_apps(&[A.to_string()], 0)).is_ok());
    assert_eq!(as_app(UA, || lp.grant_default_permissions_to_active_lui_app(A, 0)).unwrap_err().exception_code(), Some(EX_SECURITY));
}

#[test]
fn install_registers_the_five_services_with_the_service_manager() {
    use rbsm::ServiceManager;
    let h = harness();
    let sm = ServiceManager::new();
    let cm = SpIBinder::Local(std::sync::Arc::new(sm.clone()));
    let faces = rbsvc_perm::install(&cm, &h.svc).unwrap();
    let names = sm.service_names();
    for n in ["permissionmgr", "appops", "permission_checker", "legacy_permission", "permission"] {
        assert!(names.iter().any(|x| x == n), "{n} registered: {names:?}");
    }
    // the binder in the registry is the face returned by install, and it answers by descriptor
    use rbifaces::r#gen::android::os::i_service_manager::{IServiceManager, ServiceManagerProxy};
    let p = ServiceManagerProxy::new(cm);
    let appops = p.get_service("appops").unwrap().unwrap();
    assert!(appops.ptr_eq(&faces.appops));
    assert_eq!(appops.interface_descriptor().unwrap(), "com.android.internal.app.IAppOpsService");
    assert_eq!(p.get_service("permissionmgr").unwrap().unwrap().interface_descriptor().unwrap(), "android.permission.IPermissionManager");
    assert_eq!(p.get_service("permission_checker").unwrap().unwrap().interface_descriptor().unwrap(), "android.permission.IPermissionChecker");
    assert_eq!(p.get_service("legacy_permission").unwrap().unwrap().interface_descriptor().unwrap(), "android.permission.ILegacyPermissionManager");
    assert_eq!(p.get_service("permission").unwrap().unwrap().interface_descriptor().unwrap(), "android.os.IPermissionController");
    // a Java client's first call: the service answers a ping
    assert!(appops.ping());
}

#[test]
fn concurrent_calls_and_effects_do_not_deadlock_or_lose_callbacks() {
    // 8 threads hammer notes and mode changes while a watcher callback re-enters the service
    let f = std::sync::Arc::new(fx());
    f.grant(A, CAMERA);
    let vib = f.h.op("android:vibrate");
    let reenter_ao = AppOpsServiceProxy::new(f.h.faces.appops.clone());
    let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let s2 = seen.clone();
    let watcher = SpIBinder::new_local(rbbinder::FnService {
        descriptor: "com.android.internal.app.IAppOpsCallback".into(),
        f: move |_c: u32, d: &mut Parcel, _r: &mut Parcel, _fl: u32| {
            d.read_interface_token().unwrap();
            let (op, uid) = (d.read_i32().unwrap(), d.read_i32().unwrap());
            // re-enter: ask the service from inside the callback (the lock must not be held)
            let _ = as_app(UA, || reenter_ao.check_operation(op, uid, "com.app1"));
            s2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            0
        },
    });
    as_app(UB, || f.aoc.start_watching_mode(vib, Some(A), None, &watcher)).unwrap();
    let mut hs = vec![];
    for t in 0..8 {
        let f = f.clone();
        hs.push(std::thread::spawn(move || {
            for i in 0..50 {
                let mode = if (i + t) % 2 == 0 { rbperm::appops::MODE_IGNORED } else { rbperm::appops::MODE_ALLOWED };
                as_sys(|| f.ao.set_mode(vib, UA, A, mode)).unwrap();
                as_app(UA, || f.aoc.note_operation(f.camera, UA, A, None, false, "", false)).unwrap();
            }
        }));
    }
    for h in hs {
        h.join().unwrap();
    }
    assert!(seen.load(std::sync::atomic::Ordering::SeqCst) >= 1, "callbacks arrived");
}
