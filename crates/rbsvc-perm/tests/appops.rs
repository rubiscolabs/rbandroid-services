//! `IAppOpsService` through the face, in process (generated proxy + hand-written client as the app).

mod common;
use common::*;

use std::sync::Arc;

use rbabi_perm::{AttributionSourceState, NotedOp, PackageTagsList};
use rbbinder::status::*;
use rbbinder::{Parcel, SpIBinder, Status};
use rbifaces::r#gen::com::android::internal::app::i_app_ops_service::{AppOpsServiceProxy, IAppOpsService, DESCRIPTOR, transactions as tx};
use rbperm::appops::*;
use rbperm::uidstate::procstate;
use rbperm::{Caller, PermissionConfig};
use rbsvc_perm::callbacks::sink::{CallbackEvent as Ev, Recorder};
use rbsvc_perm::client::AppOpsClient;
use rbsvc_perm::{Deps, Faces, PermService, UidStateEvents};

const A: &str = "com.app1";
const B: &str = "com.app2";
const UA: i32 = 10_001;
const UB: i32 = 10_002;

struct Fx {
    h: H,
    ao: AppOpsServiceProxy,
    cl: AppOpsClient,
    camera: i32,
    mic: i32,
    fine: i32,
}

fn fx() -> Fx {
    let h = harness();
    h.install(app(A, UA, 34, &[CAMERA, MIC, FINE, COARSE, CONTACTS, INTERNET]));
    h.install(app(B, UB, 34, &[CAMERA]));
    let ao = AppOpsServiceProxy::new(h.faces.appops.clone());
    let cl = AppOpsClient(h.faces.appops.clone());
    let (camera, mic, fine) = (h.op("android:camera"), h.op("android:record_audio"), h.op("android:fine_location"));
    Fx { h, ao, cl, camera, mic, fine }
}

impl Fx {
    fn grant(&self, pkg: &str, perm: &str) {
        self.h.svc.with_rbperm(|rb| rb.grant_runtime_permission(Caller::system(self.h.svc.my_pid()), pkg, perm, 0)).unwrap();
    }
    fn token(&self) -> SpIBinder {
        Recorder::new().binder()
    }
    fn note_as_a(&self, op: i32) -> rbabi_perm::SyncNotedAppOp {
        as_app(UA, || self.cl.note_operation(op, UA, A, None, false, "", false)).unwrap()
    }
}

fn sec(e: &Status) -> bool {
    e.exception_code() == Some(EX_SECURITY)
}

#[test]
fn note_check_set_mode_and_query() {
    let f = fx();
    // not granted: the runtime op is ignored and the reject is recorded
    let r = f.note_as_a(f.camera);
    assert_eq!((r.op_mode, r.op_code, r.package_name.as_deref(), r.attribution_tag), (MODE_IGNORED, f.camera, Some(A), None));
    assert_eq!(as_app(UA, || f.ao.check_operation(f.camera, UA, A)).unwrap(), MODE_IGNORED);
    f.grant(A, CAMERA);
    f.h.clock.ms_advance(1000);
    let r = f.note_as_a(f.camera);
    assert_eq!(r.op_mode, MODE_ALLOWED);
    assert_eq!(as_app(UA, || f.ao.check_operation(f.camera, UA, A)).unwrap(), MODE_ALLOWED);
    assert_eq!(as_app(UA, || f.ao.check_operation_raw(f.camera, UA, A, None)).unwrap(), MODE_ALLOWED);
    assert_eq!(as_app(UA, || f.ao.check_package(UA, A)).unwrap(), MODE_ALLOWED);
    assert_eq!(as_app(UA, || f.ao.check_package(UA, B)).unwrap(), MODE_ERRORED);

    // the app reads its own entries
    let ops = as_app(UA, || f.cl.get_ops_for_package(UA, A, Some(&[f.camera]))).unwrap().expect("an entry");
    assert_eq!(ops.len(), 1);
    assert_eq!((ops[0].package_name.as_str(), ops[0].uid), (A, UA));
    let e = &ops[0].ops[0];
    assert_eq!((e.op, e.mode), (f.camera, MODE_ALLOWED));
    let (tag, attributed) = &e.attributed[0];
    assert_eq!(tag, &None);
    let acc = attributed.access_events.as_ref().expect("access events");
    assert_eq!(acc.len(), 1);
    assert_eq!(rbabi_perm::appops::key_flags(acc[0].0), OP_FLAG_SELF);
    assert_eq!(acc[0].1.note_time, 1_700_000_001_000);
    assert_eq!(acc[0].1.duration, -1);
    assert!(attributed.reject_events.is_some(), "the earlier rejected note");
    // another app's data needs GET_APP_OPS_STATS
    assert!(sec(&as_app(UB, || f.cl.get_ops_for_package(UA, A, None)).unwrap_err()));
    // an unknown package is an empty list, not an error
    let r = as_sys(|| f.cl.get_ops_for_package(UA, "com.nope", None));
    assert!(r.is_ok());

    // setMode: needs MANAGE_APP_OPS_MODES; for a runtime op the mode derives from the permission, so use a plain op
    let vib = f.h.op("android:vibrate");
    assert!(sec(&as_app(UB, || f.ao.set_mode(vib, UA, A, MODE_IGNORED)).unwrap_err()));
    as_sys(|| f.ao.set_mode(vib, UA, A, MODE_IGNORED)).unwrap();
    assert_eq!(as_app(UA, || f.ao.check_operation(vib, UA, A)).unwrap(), MODE_IGNORED);
    assert_eq!(as_app(UA, || f.cl.note_operation(vib, UA, A, None, false, "", false)).unwrap().op_mode, MODE_IGNORED);
    as_sys(|| f.ao.set_uid_mode(vib, UA, MODE_ERRORED)).unwrap();
    assert_eq!(as_app(UA, || f.ao.check_operation(vib, UA, A)).unwrap(), MODE_ERRORED);
    as_sys(|| f.ao.reset_all_modes(0, A)).unwrap();
    assert_eq!(as_app(UA, || f.ao.check_operation(vib, UA, A)).unwrap(), MODE_ALLOWED);
    assert!(sec(&as_app(UB, || f.ao.reset_all_modes(0, A)).unwrap_err()));
}

#[test]
fn an_app_cannot_note_for_somebody_else() {
    let f = fx();
    // another uid without UPDATE_APP_OPS_STATS
    let e = as_app(UB, || f.cl.note_operation(f.camera, UA, A, None, false, "", false)).unwrap_err();
    assert!(sec(&e), "{e:?}");
    // the same for start and finish
    let e = as_app(UB, || f.cl.start_operation(&f.token(), f.camera, UA, A, None, false, false, "", false, 0, -1)).unwrap_err();
    assert!(sec(&e), "{e:?}");
    let e = as_app(UB, || f.ao.finish_operation(&f.token(), f.camera, UA, A, None)).unwrap_err();
    assert!(sec(&e), "{e:?}");
    // the system (UPDATE_APP_OPS_STATS) may
    assert!(as_sys(|| f.cl.note_operation(f.camera, UA, A, None, false, "", false)).is_ok());
    // a package that is not the uid's: not an exception (`verifyAndGetBypass` fails inside note: MODE_ERRORED)
    let r = as_app(UA, || f.cl.note_operation(f.camera, UA, B, None, false, "", false)).unwrap();
    assert_eq!(r.op_mode, MODE_ERRORED);
    // an out of range op is an IllegalArgumentException
    let e = as_app(UA, || f.cl.note_operation(9999, UA, A, None, false, "", false)).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_ILLEGAL_ARGUMENT));
}

#[test]
fn start_and_finish_track_a_running_op_per_client_token() {
    let f = fx();
    f.grant(A, MIC);
    let (c1, c2) = (f.token(), f.token());
    let ev = Recorder::new();
    as_sys(|| f.ao.start_watching_active(&[f.mic], &ev.binder())).unwrap();
    let r = as_app(UA, || f.cl.start_operation(&c1, f.mic, UA, A, None, false, false, "", false, 0, -1)).unwrap();
    assert_eq!(r.op_mode, MODE_ALLOWED);
    assert!(as_app(UA, || f.ao.is_operation_active(f.mic, UA, A)).unwrap());
    assert!(!as_app(UB, || f.ao.is_operation_active(f.mic, UA, A)).unwrap(), "others may not ask without WATCH_APPOPS");
    assert!(as_sys(|| f.ao.is_operation_active(f.mic, UA, A)).unwrap());
    // a second client starts too; finishing the first leaves it running
    as_app(UA, || f.cl.start_operation(&c2, f.mic, UA, A, None, false, false, "", false, 0, -1)).unwrap();
    as_app(UA, || f.ao.finish_operation(&c1, f.mic, UA, A, None)).unwrap();
    assert!(as_app(UA, || f.ao.is_operation_active(f.mic, UA, A)).unwrap());
    as_app(UA, || f.ao.finish_operation(&c2, f.mic, UA, A, None)).unwrap();
    assert!(!as_app(UA, || f.ao.is_operation_active(f.mic, UA, A)).unwrap());
    // active callbacks: one "true" when the op became running, one "false" when the last client finished
    let evs = ev.take();
    let act: Vec<bool> = evs.iter().filter_map(|e| if let Ev::OpActiveChanged { active, .. } = e { Some(*active) } else { None }).collect();
    assert_eq!(act, vec![true, false], "{evs:?}");
    // the running op shows in the queries while it runs
    as_app(UA, || f.cl.start_operation(&c1, f.mic, UA, A, Some("feature"), false, false, "", false, 0, -1)).ok();
    let all = as_sys(|| f.cl.get_packages_for_ops(Some(&[f.mic]))).unwrap().unwrap();
    assert_eq!(all[0].package_name, A);
    // getUidOps lists the uid-level modes only
    as_sys(|| f.ao.set_uid_mode(f.h.op("android:vibrate"), UA, MODE_IGNORED)).unwrap();
    let uid_ops = as_sys(|| f.cl.get_uid_ops(UA, None)).unwrap().unwrap();
    assert!(uid_ops.iter().any(|p| p.ops.iter().any(|o| o.op == f.h.op("android:vibrate") && o.mode == MODE_IGNORED)));
    let dev = as_sys(|| f.cl.get_packages_for_ops_for_device(Some(&[f.mic]), "default:0")).unwrap().unwrap();
    assert_eq!(dev.len(), all.len());
    assert!(as_sys(|| f.cl.get_packages_for_ops_for_device(Some(&[f.mic]), "other:1")).unwrap().is_none());
    // without any ops queried: null, not an empty list
    assert!(as_sys(|| f.cl.get_packages_for_ops(Some(&[f.h.op("android:send_sms")]))).unwrap().is_none());
}

#[test]
fn mode_watchers_hear_changes_and_stop() {
    let f = fx();
    let vib = f.h.op("android:vibrate");
    let w = Recorder::new();
    as_app(UB, || f.cl.start_watching_mode(vib, Some(A), None, &w.binder())).unwrap();
    assert_eq!(f.h.svc.watcher_count(), 1);
    as_sys(|| f.ao.set_mode(vib, UA, A, MODE_IGNORED)).unwrap();
    assert_eq!(w.take(), vec![Ev::OpChanged { op: vib, uid: UA, package: Some(A.into()), device: "default:0".into() }]);
    // an unrelated op does not call back
    // (a watcher registered for a package hears every op change of that package, reported as the op it watches: AppOpsService.notifyOpChanged)
    as_sys(|| f.ao.set_mode(f.h.op("android:wake_lock"), UB, B, MODE_IGNORED)).unwrap();
    assert!(w.is_empty(), "{:?}", w.take());
    as_app(UB, || f.cl.stop_watching_mode(&w.binder())).unwrap();
    assert_eq!(f.h.svc.watcher_count(), 0, "the binder is forgotten with its last registration");
    as_sys(|| f.ao.set_mode(vib, UA, A, MODE_ALLOWED)).unwrap();
    assert!(w.is_empty());

    // flags + "every op" watcher (OP_NONE), the same binder registered twice keeps one watcher
    as_app(UB, || f.cl.start_watching_mode(-1, None, Some(WATCH_FOREGROUND_CHANGES), &w.binder())).unwrap();
    as_app(UB, || f.cl.start_watching_mode(vib, Some(B), None, &w.binder())).unwrap();
    assert_eq!(f.h.svc.watcher_count(), 1);
    as_sys(|| f.ao.set_mode(vib, UA, A, MODE_ERRORED)).unwrap();
    assert!(!w.is_empty());
    // an invalid op is refused
    let e = as_app(UB, || f.cl.start_watching_mode(5000, None, None, &w.binder())).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_ILLEGAL_ARGUMENT));
}

#[test]
fn started_and_noted_watchers_see_what_they_may() {
    let f = fx();
    f.grant(A, CAMERA);
    f.grant(B, CAMERA);
    let all = Recorder::new(); // the system watches every uid
    let own = Recorder::new(); // an app only sees its own uid
    as_sys(|| {
        f.ao.start_watching_started(&[f.camera], &all.binder()).unwrap();
        f.ao.start_watching_noted(&[f.camera], &all.binder()).unwrap();
    });
    as_app(UB, || {
        f.ao.start_watching_started(&[f.camera], &own.binder()).unwrap();
        f.ao.start_watching_noted(&[f.camera], &own.binder()).unwrap();
    });
    // empty ops are refused for started / noted watchers
    let e = as_app(UB, || f.ao.start_watching_noted(&[], &own.binder())).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_ILLEGAL_ARGUMENT));

    f.note_as_a(f.camera);
    as_app(UA, || f.cl.start_operation(&f.token(), f.camera, UA, A, None, false, false, "", false, 0, -1)).unwrap();
    let got = all.take();
    assert!(got.iter().any(|e| matches!(e, Ev::OpNoted { op, uid: UA, mode: MODE_ALLOWED, .. } if *op == f.camera)), "{got:?}");
    assert!(got.iter().any(|e| matches!(e, Ev::OpStarted { op, uid: UA, started_type, .. } if *op == f.camera && *started_type == START_TYPE_STARTED)), "{got:?}");
    assert!(own.is_empty(), "app B does not see app A's accesses");
    as_app(UB, || f.cl.note_operation(f.camera, UB, B, None, false, "", false)).unwrap();
    assert!(own.take().iter().any(|e| matches!(e, Ev::OpNoted { uid: UB, .. })));
    as_sys(|| {
        f.ao.stop_watching_started(&all.binder()).unwrap();
        f.ao.stop_watching_noted(&all.binder()).unwrap();
    });
    assert!(all.take().len() <= 2);
    f.note_as_a(f.camera);
    assert!(all.is_empty());
}

#[test]
fn async_noted_ops_reach_the_watcher_or_wait_for_extract() {
    let f = fx();
    f.grant(A, CAMERA);
    let w = Recorder::new();
    as_app(UA, || f.ao.start_watching_async_noted(A, &w.binder())).unwrap();
    as_app(UA, || f.cl.note_operation(f.camera, UA, A, Some("feat"), true, "stack trace", true)).unwrap();
    let got = w.take();
    assert_eq!(got.len(), 1, "{got:?}");
    match &got[0] {
        Ev::AsyncOpNoted(a) => {
            assert_eq!((a.op_code, a.noting_uid, a.attribution_tag.as_deref(), a.message.as_str()), (f.camera, UA, None, "stack trace"));
        }
        e => panic!("{e:?}"),
    }
    as_app(UA, || f.ao.stop_watching_async_noted(A, &w.binder())).unwrap();
    assert_eq!(f.h.svc.watcher_count(), 0);
    as_app(UA, || f.cl.note_operation(f.camera, UA, A, None, true, "kept", true)).unwrap();
    assert!(w.is_empty());
    let kept = as_app(UA, || f.cl.extract_async_ops(A)).unwrap().expect("one queued");
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].message, "kept");
    assert!(as_app(UA, || f.cl.extract_async_ops(A)).unwrap().is_none(), "nothing left: null");
}

fn chain(proxy_uid: i32, proxy_pkg: &str, proxied_uid: i32, proxied_pkg: &str) -> AttributionSourceState {
    let mut tail = AttributionSourceState::new(proxied_uid, proxied_pkg, None);
    tail.next = Some(vec![]);
    let mut head = AttributionSourceState::new(proxy_uid, proxy_pkg, None);
    head.next = Some(vec![tail]);
    head
}

#[test]
fn proxy_operations_record_both_ends() {
    let f = fx();
    f.grant(A, CAMERA);
    f.grant(B, CAMERA);
    let src = chain(UB, B, UA, A);
    let r = as_app(UB, || f.cl.note_proxy_operation_with_state(f.camera, &src, false, "m", false, false)).unwrap();
    assert_eq!((r.op_mode, r.package_name.as_deref()), (MODE_ALLOWED, Some(A)));
    let ea = as_sys(|| f.cl.get_ops_for_package(UA, A, Some(&[f.camera]))).unwrap().unwrap();
    let entry = &ea[0].ops[0].attributed[0].1;
    let (key, ev) = &entry.access_events.as_ref().unwrap()[0];
    // an app that does not hold UPDATE_APP_OPS_STATS is an *untrusted* proxy
    assert_eq!(rbabi_perm::appops::key_flags(*key), OP_FLAG_UNTRUSTED_PROXIED);
    let px = ev.proxy.as_ref().expect("proxy info");
    assert_eq!((px.uid, px.package_name.as_deref(), px.device_id.as_str()), (UB, Some(B), "default:0"));
    let eb = as_sys(|| f.cl.get_ops_for_package(UB, B, Some(&[f.camera]))).unwrap().unwrap();
    assert_eq!(rbabi_perm::appops::key_flags(eb[0].ops[0].attributed[0].1.access_events.as_ref().unwrap()[0].0), OP_FLAG_UNTRUSTED_PROXY);

    // the system proxying is trusted
    let src2 = chain(1000, "android", UA, A);
    as_sys(|| f.cl.note_proxy_operation_with_state(f.camera, &src2, false, "", false, false)).unwrap();
    let ea = as_sys(|| f.cl.get_ops_for_package(UA, A, Some(&[f.camera]))).unwrap().unwrap();
    let flags: Vec<i32> =
        ea[0].ops[0].attributed[0].1.access_events.as_ref().unwrap().iter().map(|(k, _)| rbabi_perm::appops::key_flags(*k)).collect();
    assert!(flags.contains(&OP_FLAG_TRUSTED_PROXIED), "{flags:?}");
    // a stranger cannot make claims about two other uids
    let e = as_uid(10_003, 5003, || f.cl.note_proxy_operation_with_state(f.camera, &src, false, "", false, false)).unwrap_err();
    assert!(sec(&e), "{e:?}");

    // start / finish both ends; isProxying sees the running proxied op
    let client = f.token();
    as_sys(|| f.cl.start_proxy_operation_with_state(&client, f.camera, &chain(1000, "android", UA, A), false, false, "", false, false, 0, 0, 7)).unwrap();
    assert!(as_app(UA, || f.ao.is_operation_active(f.camera, UA, A)).unwrap());
    as_sys(|| f.cl.finish_proxy_operation_with_state(&client, f.camera, &chain(1000, "android", UA, A), false)).unwrap();
    assert!(!as_app(UA, || f.ao.is_operation_active(f.camera, UA, A)).unwrap());
}

/// A raw request: interface token + whatever `f` writes.
fn raw(b: &SpIBinder, code: u32, flags: u32, f: impl FnOnce(&mut Parcel)) -> std::result::Result<Parcel, Status> {
    let mut d = Parcel::new();
    d.write_interface_token(DESCRIPTOR);
    f(&mut d);
    let mut r = b.transact(code, &d, flags).map_err(Status::Transport)?;
    if flags & rbbinder::FLAG_ONEWAY == 0 {
        Status::read_header(&mut r)?;
    }
    Ok(r)
}

#[test]
fn the_deprecated_attribution_source_form_verifies_the_caller_like_java_does() {
    let f = fx();
    f.grant(A, CAMERA);
    f.grant(B, CAMERA);
    let b = &f.h.faces.appops;
    let call = |src: &AttributionSourceState, pid: i32, uid: i32| {
        as_uid(uid, pid, || {
            raw(b, tx::NOTE_PROXY_OPERATION, 0, |d| {
                d.write_i32(f.camera);
                rbbinder::parcelable::write_typed_object(d, Some(src));
                d.write_bool(false);
                d.write_str16("m");
                d.write_bool(false);
                d.write_bool(false);
            })
        })
    };
    let mut ok = chain(UB, B, UA, A);
    ok.pid = 5002;
    let mut r = call(&ok, 5002, UB).unwrap();
    let s: rbabi_perm::SyncNotedAppOp = rbbinder::parcelable::read_typed_object(&mut r).unwrap().unwrap();
    assert_eq!(s.op_mode, MODE_ALLOWED);
    // the source claims another uid than the caller's
    let e = call(&ok, 5002, 10_003).unwrap_err();
    assert!(sec(&e));
    assert!(matches!(&e, Status::Exception { message, .. } if message == "Calling uid: 10003 doesn't match source uid: 10002"), "{e:?}");
    // a pid that is not the caller's
    ok.pid = 1234;
    let e = call(&ok, 5002, UB).unwrap_err();
    assert!(matches!(&e, Status::Exception { message, .. } if message == "Calling pid: 5002 doesn't match source pid: 1234"), "{e:?}");
    // an unset pid is accepted
    ok.pid = -1;
    assert!(call(&ok, 5002, UB).is_ok());
}

#[test]
fn virtual_devices_other_than_the_default_are_ignored_and_not_recorded() {
    let f = fx();
    f.grant(A, CAMERA);
    let b = &f.h.faces.appops;
    let r = as_app(UA, || {
        raw(b, tx::NOTE_OPERATION_FOR_DEVICE, 0, |d| {
            d.write_i32(f.camera);
            d.write_i32(UA);
            d.write_str16(A);
            d.write_string16(None);
            d.write_i32(2); // virtualDeviceId
            d.write_bool(false);
            d.write_str16("");
            d.write_bool(false);
        })
    });
    let mut r = r.unwrap();
    let s: rbabi_perm::SyncNotedAppOp = rbbinder::parcelable::read_typed_object(&mut r).unwrap().unwrap();
    assert_eq!(s.op_mode, MODE_IGNORED);
    assert_eq!(as_app(UA, || f.ao.check_operation_for_device(f.camera, UA, A, None, 2)).unwrap(), MODE_IGNORED);
    assert_eq!(as_app(UA, || f.ao.check_operation_for_device(f.camera, UA, A, None, 0)).unwrap(), MODE_ALLOWED);
    assert!(as_app(UA, || f.cl.get_ops_for_package(UA, A, Some(&[f.camera]))).unwrap().is_none(), "nothing recorded");
}

#[test]
fn notes_in_batch_are_applied_without_a_reply() {
    let f = fx();
    f.grant(A, CAMERA);
    let w = Recorder::new();
    as_sys(|| f.ao.start_watching_noted(&[f.camera], &w.binder())).unwrap();
    let n = NotedOp {
        op: f.camera,
        uid: UA,
        package_name: Some(A.into()),
        attribution_tag: None,
        virtual_device_id: 0,
        message: None,
        should_collect_async_noted_op: false,
        should_collect_message: false,
    };
    as_app(UA, || f.cl.note_operations_in_batch(&[(n.clone(), 3)])).unwrap();
    assert!(!w.is_empty(), "the note happened");
    assert!(as_app(UA, || f.cl.get_ops_for_package(UA, A, Some(&[f.camera]))).unwrap().is_some());
    // a spoofed uid in a batch is dropped (oneway: nobody to tell), nothing is recorded for the victim
    let mut bad = n;
    bad.uid = UB;
    bad.package_name = Some(B.into());
    as_app(UA, || f.cl.note_operations_in_batch(&[(bad, 1)])).unwrap();
    let leaked = as_sys(|| f.cl.get_ops_for_package(UB, B, Some(&[f.camera]))).unwrap();
    assert!(leaked.is_none(), "{leaked:?}");
}

#[test]
fn user_restrictions_block_ops_and_can_exclude_packages() {
    let f = fx();
    f.grant(A, CAMERA);
    f.grant(B, CAMERA);
    let token = f.token();
    // needs MANAGE_APP_OPS_RESTRICTIONS
    assert!(sec(&as_app(UA, || f.cl.set_user_restriction(f.camera, true, &token, 0, None)).unwrap_err()));
    let mut excl = PackageTagsList::default();
    excl.packages.push((B.into(), vec![]));
    as_sys(|| f.cl.set_user_restriction(f.camera, true, &token, 0, Some(&excl))).unwrap();
    assert_eq!(as_app(UA, || f.ao.check_operation(f.camera, UA, A)).unwrap(), MODE_IGNORED);
    assert_eq!(as_app(UB, || f.ao.check_operation(f.camera, UB, B)).unwrap(), MODE_ALLOWED, "B is excluded");
    as_sys(|| f.cl.set_user_restriction(f.camera, false, &token, 0, None)).unwrap();
    assert_eq!(as_app(UA, || f.ao.check_operation(f.camera, UA, A)).unwrap(), MODE_ALLOWED);
    // cross user needs INTERACT_ACROSS_USERS(_FULL); the system has it
    assert!(as_sys(|| f.cl.set_user_restriction(f.camera, true, &token, 10, None)).is_ok());
    // the whole-bundle form is for the system uid only
    let mut b = rbabi_intent::Bundle::new();
    b.put_bool("no_camera", true);
    assert!(sec(&as_app(UA, || f.ao.set_user_restrictions(&b, &token, 0)).unwrap_err()));
    as_sys(|| f.ao.set_user_restrictions(&b, &token, 0)).unwrap();
    assert_eq!(as_app(UA, || f.ao.check_operation(f.camera, UA, A)).unwrap(), MODE_IGNORED, "no_camera restricts the camera op");
    assert!(sec(&as_app(UA, || f.ao.remove_user(0)).unwrap_err()));
    as_sys(|| f.ao.remove_user(0)).unwrap();
}

#[test]
fn history_calls_answer_empty_and_enforce_their_permissions() {
    let f = fx();
    // getHistoricalOps: GET_APP_OPS_STATS, then the callback gets a bundle with an empty HistoricalOps
    let got = Arc::new(std::sync::Mutex::new(Vec::<rbabi_intent::Bundle>::new()));
    let g = got.clone();
    let cb = SpIBinder::new_local(rbbinder::FnService {
        descriptor: "android.os.IRemoteCallback".into(),
        f: move |code: u32, data: &mut Parcel, _r: &mut Parcel, _fl: u32| {
            assert_eq!(code, 1);
            assert!(data.enforce_interface("android.os.IRemoteCallback"));
            let b: rbabi_intent::Bundle = rbbinder::parcelable::read_typed_object(data).unwrap().unwrap();
            g.lock().unwrap().push(b);
            0
        },
    });
    let rcb = rbabi_intent::RemoteCallback::new(cb);
    let call = |uid: i32, pid: i32| as_uid(uid, pid, || f.ao.get_historical_ops(UA, A, "", &[], 0, 0, 0, 100, 0, &rcb));
    assert!(sec(&call(UB, 5002).unwrap_err()));
    call(1000, SYS_PID).unwrap();
    assert_eq!(got.lock().unwrap().len(), 1);
    // the answer: KEY_HISTORICAL_OPS -> HistoricalOps(begin 0, end 100) with no uids (-1)
    let b = got.lock().unwrap()[0].clone();
    match b.get("historical_ops") {
        Some(rbabi_intent::Value::Parcelable(pv)) => {
            assert_eq!(pv.class_name, "android.app.AppOpsManager$HistoricalOps");
            match &pv.payload {
                rbabi_intent::Payload::Bytes(bytes) => {
                    let mut p = Parcel::from_bytes(bytes.clone());
                    assert_eq!((p.read_i64().unwrap(), p.read_i64().unwrap(), p.read_i32().unwrap()), (0, 100, -1));
                }
                other => panic!("{other:?}"),
            }
        }
        other => panic!("{other:?}"),
    }
    // a bad time range is an IllegalArgumentException
    let e = as_sys(|| f.ao.get_historical_ops(UA, A, "", &[], 0, 0, 5, 5, 0, &rcb)).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_ILLEGAL_ARGUMENT));
    // MANAGE_APPOPS gates the maintenance calls
    assert!(sec(&as_app(UA, || f.ao.clear_history()).unwrap_err()));
    as_sys(|| f.ao.clear_history()).unwrap();
    as_sys(|| f.ao.offset_history(1000)).unwrap();
    as_sys(|| f.ao.set_history_parameters(1, 1000, 2)).unwrap();
    as_sys(|| f.ao.reset_history_parameters()).unwrap();
    as_sys(|| f.ao.reset_package_ops_no_history(A)).unwrap();
    as_sys(|| f.ao.reboot_history(10)).unwrap();
    as_sys(|| f.ao.reload_non_historical_state()).unwrap();
    // addHistoricalOps: a transaction whose argument is never read must still be answered
    assert!(sec(&as_app(UA, || raw(&f.h.faces.appops, tx::ADD_HISTORICAL_OPS, 0, |d| d.write_i32(0))).unwrap_err()));
    as_sys(|| raw(&f.h.faces.appops, tx::ADD_HISTORICAL_OPS, 0, |d| d.write_i32(1))).unwrap();
}

#[test]
fn sampling_and_misc_answers() {
    let f = fx();
    assert!(as_sys(|| f.cl.collect_runtime_app_op_access_message()).unwrap().is_none());
    let op = rbabi_perm::SyncNotedAppOp { op_mode: 0, op_code: f.camera, attribution_tag: None, package_name: Some(A.into()) };
    let cfg = as_app(UA, || f.cl.report_runtime_app_op_access_message_and_get_config(A, &op, "m")).unwrap();
    assert_eq!((cfg.sampled_op_code, cfg.acceptable_left_distance), (-1, 0));
    assert_eq!(cfg.expiration_time_since_boot_millis, 1_700_000_000_000 + 3_600_000);
    assert_eq!(f.ao.permission_to_op_code(CAMERA).unwrap(), f.camera);
    assert_eq!(f.ao.permission_to_op_code("no.such.permission").unwrap(), -1);
    assert_eq!(f.ao.permission_to_op_code("").unwrap(), -1);
    assert!(f.ao.should_collect_notes(f.camera).unwrap());
    assert_eq!(f.ao.should_collect_notes(5000).unwrap_err().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
    // audio: no restriction manager, the op check answers; setters need MANAGE_APP_OPS_MODES
    assert_eq!(as_app(UA, || f.ao.check_audio_operation(f.mic, 1, UA, A)).unwrap(), MODE_IGNORED, "MIC not granted yet");
    assert!(sec(&as_app(UA, || f.ao.set_audio_restriction(f.mic, &[1], 1, &[])).unwrap_err()));
    as_sys(|| f.ao.set_audio_restriction(f.mic, &[1], 1, &[])).unwrap();
    as_sys(|| f.ao.set_camera_audio_restriction(1)).unwrap();
    // is_proxying with nothing running
    assert!(!as_app(UA, || f.ao.is_proxying(f.camera, A, "", UB, B)).unwrap());
    assert_eq!(as_app(UA, || f.ao.get_packages_with_non_default_uid_mode(f.camera, MODE_ALLOWED, 0)).unwrap_or_default().len(), 0);
}

#[test]
fn foreground_modes_follow_the_process_state_with_the_settle_delay() {
    let f = fx();
    f.grant(A, FINE);
    // location with only the foreground permission is MODE_FOREGROUND: allowed while the uid is in the foreground
    f.h.svc.uid_proc_state_changed(UA, procstate::TOP, PROCESS_CAPABILITY_FOREGROUND_LOCATION);
    assert_eq!(as_app(UA, || f.ao.check_operation(f.fine, UA, A)).unwrap(), MODE_ALLOWED);
    let w = Recorder::new();
    as_app(UB, || f.cl.start_watching_mode(f.fine, Some(A), Some(WATCH_FOREGROUND_CHANGES), &w.binder())).unwrap();
    // the app goes to the background: the change is committed after the settle time, by the scheduler
    f.h.svc.uid_proc_state_changed(UA, procstate::SERVICE, 0);
    assert_eq!(as_app(UA, || f.ao.check_operation(f.fine, UA, A)).unwrap(), MODE_ALLOWED, "not settled yet");
    f.h.sched.advance(4900); // the settle time after the top state is 5 s (KEY_TOP_STATE_SETTLE_TIME)
    assert_eq!(as_app(UA, || f.ao.check_operation(f.fine, UA, A)).unwrap(), MODE_ALLOWED);
    f.h.sched.advance(200);
    assert_eq!(as_app(UA, || f.ao.check_operation(f.fine, UA, A)).unwrap(), MODE_IGNORED);
    assert!(w.take().iter().any(|e| matches!(e, Ev::OpChanged { op, uid: UA, .. } if *op == f.fine)), "foreground watchers are told");
    // back to the top: immediately allowed
    f.h.svc.uid_proc_state_changed(UA, procstate::TOP, PROCESS_CAPABILITY_FOREGROUND_LOCATION);
    assert_eq!(as_app(UA, || f.ao.check_operation(f.fine, UA, A)).unwrap(), MODE_ALLOWED);
    // a process death finishes the running ops of the uid
    f.grant(A, MIC);
    as_app(UA, || f.cl.start_operation(&f.token(), f.mic, UA, A, None, false, false, "", false, 0, -1)).unwrap();
    assert!(as_app(UA, || f.ao.is_operation_active(f.mic, UA, A)).unwrap());
    f.h.svc.uid_process_death(UA);
    assert!(!as_app(UA, || f.ao.is_operation_active(f.mic, UA, A)).unwrap());
}

#[test]
fn appops_state_survives_a_restart() {
    let h = harness_with(false);
    h.install(app(A, UA, 34, &[INTERNET]));
    let ao = AppOpsServiceProxy::new(h.faces.appops.clone());
    let vib = h.op("android:vibrate");
    as_sys(|| ao.set_mode(vib, UA, A, MODE_IGNORED)).unwrap();
    assert!(h.store.0.lock().unwrap().files.contains_key("appops.rbstate"));
    let mut deps = Deps::new(Box::new(h.store.clone()));
    deps.clock = h.clock.clone();
    let svc2 = PermService::new(system_config(), PermissionConfig::default(), rbperm::AppOpsConfig::default(), deps);
    svc2.load().unwrap();
    use rbsvc_perm::PackageEvents;
    svc2.package_added(platform_package());
    svc2.package_added(app(A, UA, 34, &[INTERNET]));
    svc2.package_installed(A, 0, &rbperm::InstalledParams::default());
    let ao2 = AppOpsServiceProxy::new(Faces::new(&svc2).appops);
    assert_eq!(as_app(UA, || ao2.check_operation(vib, UA, A)).unwrap(), MODE_IGNORED);
}

#[test]
fn wrong_interface_and_truncated_requests() {
    let f = fx();
    let b = &f.h.faces.appops;
    let mut d = Parcel::new();
    d.write_interface_token("com.android.internal.app.IOther");
    let mut r = b.transact(tx::NOTE_OPERATION, &d, 0).unwrap();
    assert_eq!(Status::read_header(&mut r).unwrap_err().exception_code(), Some(EX_SECURITY));
    // truncated hand-written request: transport error, the service survives
    let r = raw(b, tx::START_OPERATION, 0, |d| d.write_i32(1));
    assert!(r.is_err());
    assert_eq!(as_app(UA, || f.ao.check_operation(f.camera, UA, A)).unwrap(), MODE_IGNORED);
    // null callback to startWatchingMode is a no-op, not an error
    raw(b, tx::START_WATCHING_MODE, 0, |d| {
        d.write_i32(f.camera);
        d.write_string16(None);
        d.write_strong_binder(None);
    })
    .unwrap();
}

#[derive(Default)]
struct Seen(std::sync::Mutex<Vec<(i32, i32, String, bool)>>);
impl rbsvc_perm::ActiveOpsObserver for Seen {
    fn op_active_changed(&self, op: i32, uid: i32, package: &str, _tag: Option<&str>, active: bool) {
        self.0.lock().unwrap().push((op, uid, package.to_string(), active));
    }
}

#[test]
fn active_ops_observers_are_pushed_start_and_finish_without_any_binder_watcher() {
    let f = fx();
    f.grant(A, MIC);
    let seen = Arc::new(Seen::default());
    f.h.svc.add_active_ops_observer(seen.clone());
    let second = Arc::new(Seen::default());
    f.h.svc.add_active_ops_observer(second.clone());
    let (c1, c2) = (f.token(), f.token());
    as_app(UA, || f.cl.start_operation(&c1, f.mic, UA, A, None, false, false, "", false, 0, -1)).unwrap();
    assert_eq!(*seen.0.lock().unwrap(), vec![(f.mic, UA, A.to_string(), true)]);
    // a second client of the same op does not flip it; finishing one of two does not either
    as_app(UA, || f.cl.start_operation(&c2, f.mic, UA, A, None, false, false, "", false, 0, -1)).unwrap();
    as_app(UA, || f.ao.finish_operation(&c1, f.mic, UA, A, None)).unwrap();
    assert_eq!(seen.0.lock().unwrap().len(), 1);
    as_app(UA, || f.ao.finish_operation(&c2, f.mic, UA, A, None)).unwrap();
    assert_eq!(*seen.0.lock().unwrap(), vec![(f.mic, UA, A.to_string(), true), (f.mic, UA, A.to_string(), false)]);
    // every observer hears it, and the binder watchers are not needed (none registered)
    assert_eq!(*second.0.lock().unwrap(), *seen.0.lock().unwrap());
    assert_eq!(f.h.svc.watcher_count(), 0);
}

#[test]
fn an_observer_may_call_back_into_the_service_and_binder_watchers_still_work() {
    struct Reader(Arc<rbsvc_perm::PermService>, std::sync::Mutex<Vec<bool>>);
    impl rbsvc_perm::ActiveOpsObserver for Reader {
        fn op_active_changed(&self, op: i32, _uid: i32, _package: &str, _tag: Option<&str>, _active: bool) {
            // what the shell does: read who runs the op right now
            let any = self.0.read_rbperm(|rb| {
                rb.appops.get_packages_for_ops(&rb.perms, rbperm::host::Caller::new(1000, 1), Some(&[op])).map(|ps| ps.iter().any(|p| p.ops.iter().any(|e| e.is_running()))).unwrap_or(false)
            });
            self.1.lock().unwrap().push(any);
        }
    }
    let f = fx();
    f.grant(A, MIC);
    let r = Arc::new(Reader(f.h.svc.clone(), Default::default()));
    f.h.svc.add_active_ops_observer(r.clone());
    let ev = Recorder::new();
    as_sys(|| f.ao.start_watching_active(&[f.mic], &ev.binder())).unwrap();
    let c = f.token();
    as_app(UA, || f.cl.start_operation(&c, f.mic, UA, A, None, false, false, "", false, 0, -1)).unwrap();
    as_app(UA, || f.ao.finish_operation(&c, f.mic, UA, A, None)).unwrap();
    assert_eq!(*r.1.lock().unwrap(), vec![true, false]);
    let act: Vec<bool> = ev.take().iter().filter_map(|e| if let Ev::OpActiveChanged { active, .. } = e { Some(*active) } else { None }).collect();
    assert_eq!(act, vec![true, false]);
}
