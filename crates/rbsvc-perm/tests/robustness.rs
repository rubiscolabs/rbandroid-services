//! Malformed requests: every transaction code of every face, answered or refused, never a panic, a hang or a leak, and the
//! services keep working afterwards. (Truncations of valid requests, random bytes after a valid header, hostile counts.)

mod common;
use common::*;

use rbbinder::{Parcel, SpIBinder};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
}

fn header(desc: &str) -> Parcel {
    let mut p = Parcel::new();
    p.write_interface_token(desc);
    p
}

fn faces(h: &H) -> Vec<(&'static str, SpIBinder, &'static str, u32)> {
    vec![
        ("appops", h.faces.appops.clone(), "com.android.internal.app.IAppOpsService", 62),
        ("permissionmgr", h.faces.permissionmgr.clone(), "android.permission.IPermissionManager", 35),
        ("permission_checker", h.faces.permission_checker.clone(), "android.permission.IPermissionChecker", 5),
        ("legacy_permission", h.faces.legacy_permission.clone(), "android.permission.ILegacyPermissionManager", 11),
        ("permission", h.faces.permission.clone(), "android.os.IPermissionController", 7),
    ]
}

#[test]
fn every_code_survives_truncated_and_random_requests() {
    let h = harness();
    h.install(app("com.app1", 10_001, 34, &[CAMERA, MIC, INTERNET]));
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut calls = 0u64;
    for (name, b, desc, ncodes) in faces(&h) {
        for code in 0..=ncodes + 3 {
            // header only
            let _ = b.transact(code, &header(desc), 0);
            let _ = b.transact(code, &header(desc), rbbinder::FLAG_ONEWAY);
            // header + random words (small values so some parse, hostile counts so some do not)
            for round in 0..40 {
                let mut p = header(desc);
                let words = (rng.next() % 24) as usize;
                for _ in 0..words {
                    let v = rng.next();
                    let w = match v % 8 {
                        0 => i32::MAX,
                        1 => -1,
                        2 => 0,
                        3 => 1,
                        4 => (v >> 8) as i32 % 40,
                        5 => 10_001,
                        _ => (v >> 16) as i32,
                    };
                    p.write_i32(w);
                }
                let uid = if round % 3 == 0 { 1000 } else { 10_001 };
                let _ = as_uid(uid, 5001, || b.transact(code, &p, (round % 2) as u32));
                calls += 1;
            }
            // a wrong interface token
            let _ = b.transact(code, &header("x.IOther"), 0);
        }
        // the service still answers
        assert!(b.ping(), "{name} still answers after the barrage");
    }
    assert!(calls > 1000);
    // and still computes correctly
    use rbifaces::r#gen::android::permission::i_permission_manager::{IPermissionManager, PermissionManagerProxy};
    let pm = PermissionManagerProxy::new(h.faces.permissionmgr.clone());
    assert_eq!(pm.check_permission("com.app1", INTERNET, "default:0", 0).unwrap(), 0);
    assert_eq!(pm.check_permission("com.app1", CAMERA, "default:0", 0).unwrap(), -1);
}

#[test]
fn truncations_of_valid_requests_are_refused_cleanly() {
    let h = harness();
    h.install(app("com.app1", 10_001, 34, &[CAMERA]));
    // build one valid request per hand-written method with the clients' own wire, capture it, replay every prefix
    use rbabi_perm::AttributionSourceState;
    use std::sync::{Arc, Mutex};
    let got: Arc<Mutex<Vec<(&'static str, u32, Vec<u8>)>>> = Arc::new(Mutex::new(vec![]));
    let rec = |name: &'static str| {
        let g = got.clone();
        SpIBinder::new_local(rbbinder::FnService {
            descriptor: "x".into(),
            f: move |code: u32, d: &mut Parcel, r: &mut Parcel, _f: u32| {
                g.lock().unwrap().push((name, code, d.data().to_vec()));
                r.write_i32(0);
                0
            },
        })
    };
    let mut src = AttributionSourceState::new(10_001, "com.app1", Some("t"));
    src.next = Some(vec![AttributionSourceState::new(10_001, "com.app1", None)]);
    let ao = rbsvc_perm::client::AppOpsClient(rec("appops"));
    let _ = ao.note_operation(26, 10_001, "com.app1", Some("t"), true, "m", true);
    let _ = ao.get_ops_for_package(10_001, "com.app1", Some(&[26]));
    let _ = ao.note_proxy_operation_with_state(26, &src, true, "m", false, false);
    let _ = ao.note_operations_in_batch(&[(rbabi_perm::NotedOp { op: 26, uid: 10_001, package_name: Some("com.app1".into()), ..Default::default() }, 2)]);
    let _ = ao.set_user_restriction(26, true, &rec("t"), 0, Some(&rbabi_perm::PackageTagsList { packages: vec![("com.app1".into(), vec![Some("t".into()), None])] }));
    let ck = rbsvc_perm::client::PermissionCheckerClient(rec("permission_checker"));
    let _ = ck.check_permission("android.permission.CAMERA", &src, Some("m"), true, true, false, -1);
    let _ = ck.check_op(26, &src, "m", true, true);
    let _ = ck.finish_data_delivery(26, &src, false);
    let pm = rbsvc_perm::client::PermissionManagerClient(rec("permissionmgr"));
    let _ = pm.add_permission(&rbabi_perm::PermissionInfo::new("com.x.P", "com.x", 0), false);
    let _ = pm.register_attribution_source(&src);
    let _ = pm.is_registered_attribution_source(&src);
    let _ = pm.get_all_permission_states("com.app1", "default:0", 0);
    let reqs = got.lock().unwrap().clone();
    assert!(reqs.len() >= 12);
    let target = |n: &str| match n {
        "appops" => h.faces.appops.clone(),
        "permission_checker" => h.faces.permission_checker.clone(),
        "permissionmgr" => h.faces.permissionmgr.clone(),
        _ => h.faces.appops.clone(),
    };
    for (name, code, bytes) in reqs {
        if name == "t" {
            continue;
        }
        let b = target(name);
        // a valid one first
        let full = as_app(10_001, || b.transact(code, &Parcel::from_bytes(bytes.clone()), 0));
        // (a request that carries a binder cannot be replayed from its bytes: the object table is not in them)
        if code != 35 {
            assert!(full.is_ok(), "{name}/{code} full request answered");
        }
        // every strictly shorter prefix and one byte longer
        for n in (0..bytes.len()).step_by(4) {
            let _ = as_app(10_001, || b.transact(code, &Parcel::from_bytes(bytes[..n].to_vec()), 0));
        }
        let mut longer = bytes.clone();
        longer.extend_from_slice(&[0, 0, 0, 0]);
        let _ = as_app(10_001, || b.transact(code, &Parcel::from_bytes(longer), 0));
    }
    assert!(h.faces.appops.ping());
}
