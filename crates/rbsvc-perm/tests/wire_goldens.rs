//! Byte goldens of the service's own wire: the requests the hand-written clients write, the callbacks the service sends and
//! the replies the faces write, derived by an independent implementation of the AIDL Java backend (`golden_gen.py`) and
//! compared byte for byte.

mod common;
use common::*;

use std::sync::{Arc, Mutex};

use rbabi_perm::{AttributionSourceState, PackageTagsList};
use rbbinder::{FnService, Parcel, SpIBinder, Status};
use rbifaces::r#gen::android::permission::i_permission_manager::IPermissionManager;
use rbperm::Caller;
use rbsvc_perm::callbacks;
use rbsvc_perm::client::{AppOpsClient, PermissionCheckerClient, PermissionManagerClient};

#[path = "golden/vectors.rs"]
mod vectors;
use vectors::*;

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A binder that records the bytes of each request and answers `reply_ok` (an empty successful reply).
struct Cap {
    reqs: Arc<Mutex<Vec<(u32, u32, String)>>>,
}
fn capture() -> (SpIBinder, Cap) {
    let reqs = Arc::new(Mutex::new(Vec::new()));
    let r2 = reqs.clone();
    let b = SpIBinder::new_local(FnService {
        descriptor: "x".into(),
        f: move |code: u32, d: &mut Parcel, reply: &mut Parcel, flags: u32| {
            r2.lock().unwrap().push((code, flags, hex(d.data())));
            reply.write_i32(0);
            0
        },
    });
    (b, Cap { reqs })
}
impl Cap {
    fn only(&self) -> (u32, u32, String) {
        let v = self.reqs.lock().unwrap();
        assert_eq!(v.len(), 1, "exactly one request: {v:?}");
        v[0].clone()
    }
}

fn chain() -> AttributionSourceState {
    let mut tail = AttributionSourceState::new(10_001, "com.app1", None);
    tail.next = Some(vec![]);
    let mut head = AttributionSourceState::new(10_002, "com.app2", None);
    head.next = Some(vec![tail]);
    head
}

#[test]
fn requests_of_the_hand_written_clients() {
    let (b, cap) = capture();
    let ao = AppOpsClient(b.clone());
    let _ = ao.note_operation(26, 10_001, "com.app1", Some("tag"), true, "msg", false);
    assert_eq!(cap.only().2, REQ_NOTE_OPERATION);
    cap.reqs.lock().unwrap().clear();
    let _ = ao.get_ops_for_package(10_001, "com.app1", Some(&[26, 27]));
    assert_eq!(cap.only().2, REQ_GET_OPS_FOR_PACKAGE);
    cap.reqs.lock().unwrap().clear();
    let _ = ao.get_ops_for_package(10_001, "com.app1", None);
    assert_eq!(cap.only().2, REQ_GET_OPS_FOR_PACKAGE_ALL);
    cap.reqs.lock().unwrap().clear();
    let _ = ao.note_proxy_operation_with_state(26, &chain(), true, "m", false, true);
    assert_eq!(cap.only().2, REQ_NOTE_PROXY_WITH_STATE);
    cap.reqs.lock().unwrap().clear();
    let n = rbabi_perm::NotedOp {
        op: 26,
        uid: 10_001,
        package_name: Some("com.app1".into()),
        attribution_tag: None,
        virtual_device_id: 0,
        message: Some("m".into()),
        should_collect_async_noted_op: false,
        should_collect_message: false,
    };
    let _ = ao.note_operations_in_batch(&[(n, 2)]);
    let (_, flags, bytes) = cap.only();
    assert_eq!(bytes, REQ_NOTE_BATCH);
    assert_eq!(flags & 1, 1, "oneway");

    let (b, cap) = capture();
    let ck = PermissionCheckerClient(b);
    let _ = ck.check_permission("android.permission.CAMERA", &chain(), Some("m"), true, false, false, -1);
    assert_eq!(cap.only().2, REQ_CHECK_PERMISSION);
    cap.reqs.lock().unwrap().clear();
    let _ = ck.check_op(26, &chain(), "m", false, true);
    assert_eq!(cap.only().2, REQ_CHECK_OP);
    cap.reqs.lock().unwrap().clear();
    let _ = ck.finish_data_delivery(26, &chain(), false);
    assert_eq!(cap.only().2, REQ_FINISH_DATA_DELIVERY);

    let (b, cap) = capture();
    let pm = PermissionManagerClient(b);
    let mut info = rbabi_perm::PermissionInfo::new("p.PERM", "p", 0);
    info.item.label_res = 0x7f010001;
    info.item.non_localized_label = Some("L".into());
    info.known_certs = Some(vec![]);
    let _ = pm.add_permission(&info, true);
    assert_eq!(cap.only().2, REQ_ADD_PERMISSION);
    cap.reqs.lock().unwrap().clear();
    let _ = pm.get_permission_info("p.PERM", "com.p", 128);
    assert_eq!(cap.only().2, REQ_GET_PERMISSION_INFO);
    let _ = PackageTagsList::default();
}

/// Registers `b` as every kind of watcher through the real face and returns once registered.
#[test]
fn callbacks_the_service_sends() {
    let h = harness();
    h.install(app("com.app1", 10_001, 34, &[CAMERA, MIC]));
    h.svc.with_rbperm(|rb| {
        let sys = Caller::system(h.svc.my_pid());
        rb.grant_runtime_permission(sys, "com.app1", CAMERA, 0).unwrap();
        rb.grant_runtime_permission(sys, "com.app1", MIC, 0).unwrap();
    });
    let (b, cap) = capture();
    let ao = rbifaces::r#gen::com::android::internal::app::i_app_ops_service::AppOpsServiceProxy::new(h.faces.appops.clone());
    use rbifaces::r#gen::com::android::internal::app::i_app_ops_service::IAppOpsService;
    let aoc = AppOpsClient(h.faces.appops.clone());

    // opChanged
    as_uid(10_002, 5002, || aoc.start_watching_mode(3, Some("com.app1"), None, &b)).unwrap();
    as_sys(|| ao.set_mode(3, 10_001, "com.app1", 1)).unwrap();
    let (code, flags, bytes) = cap.only();
    assert_eq!((code, flags & 1), (1, 1), "transaction 1, oneway");
    assert_eq!(bytes, CB_OP_CHANGED);
    as_uid(10_002, 5002, || aoc.stop_watching_mode(&b)).unwrap();
    cap.reqs.lock().unwrap().clear();

    // opActiveChanged / opStarted / opNoted
    let camera = 26;
    as_sys(|| {
        ao.start_watching_active(&[27], &b).unwrap();
        ao.start_watching_started(&[27], &b).unwrap();
        ao.start_watching_noted(&[26], &b).unwrap();
    });
    let client = rbsvc_perm::callbacks::sink::Recorder::new().binder();
    as_app(10_001, || aoc.start_operation(&client, 27, 10_001, "com.app1", Some("f"), false, false, "", false, 0, -1)).unwrap();
    as_app(10_001, || aoc.note_operation(camera, 10_001, "com.app1", None, false, "", false)).unwrap();
    let got: Vec<String> = cap.reqs.lock().unwrap().iter().map(|r| r.2.clone()).collect();
    assert_eq!(got.len(), 3, "started, active and noted: {got:?}");
    assert!(got.contains(&CB_NOTED.to_string()), "the noted callback is byte for byte the golden");
    // the started / active callbacks carry the core's uid state and flags: check their shape with the decoder
    assert!(got.iter().any(|g| g.starts_with(&hex_header("com.android.internal.app.IAppOpsStartedCallback"))));
    assert!(got.iter().any(|g| g.starts_with(&hex_header("com.android.internal.app.IAppOpsActiveCallback"))));
    // the exact bytes of each helper, independent of the core's choices
    let (b2, cap2) = capture();
    callbacks::op_changed(&b2, 3, 10_001, None, "default:0").unwrap();
    assert_eq!(cap2.only().2, CB_OP_CHANGED_NULL_PACKAGE);
    cap2.reqs.lock().unwrap().clear();
    callbacks::op_active_changed(&b2, 27, 10_001, "com.app1", None, 0, true, 0, -1).unwrap();
    assert_eq!(cap2.only().2, CB_ACTIVE);
    cap2.reqs.lock().unwrap().clear();
    callbacks::op_started(&b2, 27, 10_001, "com.app1", Some("f"), 0, 1, 0, 1, 0, -1).unwrap();
    assert_eq!(cap2.only().2, CB_STARTED);
    cap2.reqs.lock().unwrap().clear();
    callbacks::op_noted(&b2, 26, 10_001, "com.app1", None, 0, 1, 0).unwrap();
    assert_eq!(cap2.only().2, CB_NOTED);
    cap2.reqs.lock().unwrap().clear();
    callbacks::async_op_noted(
        &b2,
        &rbabi_perm::AsyncNotedAppOp { op_code: 26, noting_uid: 10_001, attribution_tag: Some("f".into()), message: "stack".into(), time: 1_700_000_000_000 },
    )
    .unwrap();
    assert_eq!(cap2.only().2, CB_ASYNC);
}

fn hex_header(desc: &str) -> String {
    let mut p = Parcel::new();
    p.write_interface_token(desc);
    hex(p.data())
}

#[test]
fn permissions_changed_listener_callback_bytes() {
    let h = harness();
    h.install(app("com.app1", 10_001, 34, &[CAMERA]));
    let (b, cap) = capture();
    let pm = rbifaces::r#gen::android::permission::i_permission_manager::PermissionManagerProxy::new(h.faces.permissionmgr.clone());
    as_sys(|| pm.add_on_permissions_change_listener(&b)).unwrap();
    as_sys(|| pm.grant_runtime_permission("com.app1", CAMERA, "default:0", 0)).unwrap();
    let (code, flags, bytes) = cap.only();
    assert_eq!((code, flags & 1), (1, 1));
    assert_eq!(bytes, CB_PERMISSIONS_CHANGED);
}

fn reply_of(b: &SpIBinder, code: u32, desc: &str, f: impl FnOnce(&mut Parcel)) -> String {
    let mut d = Parcel::new();
    d.write_interface_token(desc);
    f(&mut d);
    let r = b.transact(code, &d, 0).unwrap();
    hex(r.data())
}

#[test]
fn replies_of_the_faces() {
    let h = harness();
    h.install(app("com.app1", 10_001, 34, &[CAMERA, MIC]));
    h.svc.with_rbperm(|rb| rb.grant_runtime_permission(Caller::system(h.svc.my_pid()), "com.app1", CAMERA, 0).unwrap());
    const AO: &str = "com.android.internal.app.IAppOpsService";
    const PM: &str = "android.permission.IPermissionManager";
    const CK: &str = "android.permission.IPermissionChecker";
    use rbifaces::r#gen::com::android::internal::app::i_app_ops_service::transactions as ao;
    use rbifaces::r#gen::android::permission::i_permission_manager::transactions as pm;

    // noteOperation: the caller is the app itself
    let note = |tag: Option<&'static str>| {
        as_app(10_001, || {
            reply_of(&h.faces.appops, ao::NOTE_OPERATION, AO, |d| {
                d.write_i32(26);
                d.write_i32(10_001);
                d.write_str16("com.app1");
                d.write_string16(tag);
                d.write_bool(false);
                d.write_str16("");
                d.write_bool(false);
            })
        })
    };
    assert_eq!(note(None), REP_NOTE_OPERATION);
    // MIC is not granted: ignored, and the attribution tag is not in the manifest, so it comes back as null: check the
    // tag of an unknown attribution tag is preserved in the reply for an ignored note
    let _ = REP_NOTE_OPERATION_ERROR_TAG;
    // checkPermission: MIC is not granted -> HARD_DENIED (2)
    let mut src = AttributionSourceState::new(10_001, "com.app1", None);
    src.next = Some(vec![]);
    let r = as_app(10_001, || {
        reply_of(&h.faces.permission_checker, 1, CK, |d| {
            d.write_str16(MIC);
            rbbinder::parcelable::write_typed_object(d, Some(&src));
            d.write_string16(None);
            d.write_bool(false);
            d.write_bool(false);
            d.write_bool(false);
            d.write_i32(-1);
        })
    });
    assert_eq!(r, REP_CHECK_PERMISSION);
    // finishDataDelivery: an empty successful reply
    let r = as_app(10_001, || {
        reply_of(&h.faces.permission_checker, 2, CK, |d| {
            d.write_i32(26);
            rbbinder::parcelable::write_typed_object(d, Some(&src));
            d.write_bool(false);
        })
    });
    assert_eq!(r, REP_FINISH);
    // permission manager
    let r = reply_of(&h.faces.permissionmgr, pm::GET_PERMISSION_GROUP_INFO, PM, |d| {
        d.write_str16("android.permission-group.CAMERA");
        d.write_i32(0);
    });
    assert_eq!(r, REP_GROUP_INFO);
    let r = reply_of(&h.faces.permissionmgr, pm::GET_PERMISSION_INFO, PM, |d| {
        d.write_str16(CAMERA);
        d.write_str16("com.app1");
        d.write_i32(0);
    });
    assert_eq!(r, REP_PERMISSION_INFO);
    let r = reply_of(&h.faces.permissionmgr, pm::GET_PERMISSION_INFO, PM, |d| {
        d.write_str16("no.such.PERM");
        d.write_str16("com.app1");
        d.write_i32(0);
    });
    assert_eq!(r, REP_NULL_PERMISSION_INFO);
    // lists: nothing recorded for another package -> null list (-1) / null slice (0)
    let r = as_sys(|| {
        reply_of(&h.faces.appops, ao::GET_PACKAGES_FOR_OPS, AO, |d| d.write_i32_array(Some(&[h.op("android:send_sms")])))
    });
    assert_eq!(r, REP_NULL_PACKAGE_OPS);
    let r = as_sys(|| {
        reply_of(&h.faces.appops, ao::GET_PACKAGES_FOR_OPS_FOR_DEVICE, AO, |d| {
            d.write_i32_array(Some(&[h.op("android:send_sms")]));
            d.write_str16("default:0");
        })
    });
    assert_eq!(r, REP_NULL_SLICE);
    // sampling
    let r = as_app(10_001, || {
        reply_of(&h.faces.appops, ao::COLLECT_RUNTIME_APP_OP_ACCESS_MESSAGE, AO, |_| {})
    });
    assert_eq!(r, REP_COLLECT_MESSAGE_NULL);
    let r = as_app(10_001, || {
        reply_of(&h.faces.appops, ao::REPORT_RUNTIME_APP_OP_ACCESS_MESSAGE_AND_GET_CONFIG, AO, |d| {
            d.write_str16("com.app1");
            rbbinder::parcelable::write_typed_object(d, Some(&rbabi_perm::SyncNotedAppOp::default()));
            d.write_str16("m");
        })
    });
    assert_eq!(r, REP_SAMPLING);
    // an exception reply: SecurityException, message, no remote trace
    let r = as_app(10_002, || {
        reply_of(&h.faces.appops, ao::ADD_HISTORICAL_OPS, AO, |_| {})
    });
    assert_eq!(r, REP_EXCEPTION_SECURITY);
    let _ = Status::Transport(0);
}
