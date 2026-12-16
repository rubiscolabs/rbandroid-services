//! The binder wire format from both ends, in-process (no kernel): the typed client of
//! `rbinstalld::client` talks to `InstalldService` through a local binder, and a recording
//! service captures what the client writes, compared with bytes derived from `IInstalld.aidl`.

use std::sync::{Arc, Mutex};

use rbbinder::proc::with_calling_identity;
use rbbinder::status::*;
use rbbinder::{FnService, Parcel, SpIBinder, Status};
use rbinstalld::client::InstalldClient;
use rbinstalld::exec::FakeSpawner;
use rbinstalld::fs::{Fs, MemFs};
use rbinstalld::layout::Layout;
use rbinstalld::props::MapProps;
use rbinstalld::service::DESCRIPTOR;
use rbinstalld::types::*;
use rbinstalld::{Installd, InstalldService};

const PKG: &str = "com.example.app";

fn client_for(fs: Arc<MemFs>) -> InstalldClient {
    let d = Installd::new(
        Layout::new("/data"),
        fs,
        Arc::new(MapProps::new()),
        Arc::new(FakeSpawner::ok()),
        Arc::new(FakeSpawner::ok()),
    );
    InstalldClient::new(SpIBinder::new_local(InstalldService::new(Arc::new(d))))
}

fn skeleton() -> Arc<MemFs> {
    let fs = Arc::new(MemFs::new());
    for (p, m, u) in [
        ("/data/user/0", 0o771, 1000),
        ("/data/user_de/0", 0o771, 1000),
        ("/data/misc/profiles/cur/0", 0o771, 1000),
        ("/data/misc/profiles/ref", 0o771, 1000),
        ("/data/misc/user", 0o771, 0),
        ("/data/app", 0o771, 1000),
        ("/data/misc_ce/0/sdksandbox", 0o711, 1000),
        ("/data/misc_de/0/sdksandbox", 0o711, 1000),
    ] {
        fs.mkdir_p(p, m, u, u);
    }
    fs
}

/// Runs `f` as a caller with the given uid (the thread identity a looper thread would have).
fn as_uid<R>(uid: u32, f: impl FnOnce() -> R) -> R {
    with_calling_identity(4242, uid, f)
}

#[test]
fn every_method_roundtrips_through_the_wire() {
    let fs = skeleton();
    let c = client_for(fs.clone());
    as_uid(1000, || {
        c.create_user_data(None, 0, 0, FLAG_STORAGE_DE).unwrap();
        c.set_first_boot().unwrap();
        let args = CreateAppDataArgs {
            uuid: None,
            package_name: PKG.into(),
            user_id: 0,
            flags: FLAG_STORAGE_CE | FLAG_STORAGE_DE,
            app_id: 10123,
            previous_app_id: 0,
            se_info: "default".into(),
            target_sdk_version: 34,
        };
        let r = c.create_app_data(&args).unwrap();
        assert_eq!(r.exception_code, 0);
        assert!(r.ce_data_inode > 0);
        let rs = c.create_app_data_batched(&[args.clone(), CreateAppDataArgs { package_name: "bad!".into(), ..args.clone() }]).unwrap();
        assert_eq!((rs.len(), rs[0].exception_code, rs[1].exception_code), (2, 0, EX_ILLEGAL_ARGUMENT));
        c.reconcile_sdk_data(&ReconcileSdkDataArgs {
            package_name: PKG.into(),
            sub_dir_names: vec!["shared".into()],
            app_id: 10123,
            flags: FLAG_STORAGE_CE,
            ..Default::default()
        })
        .unwrap();
        c.restorecon_app_data(None, PKG, 0, FLAG_STORAGE_CE, 10123, "default").unwrap();
        c.migrate_app_data(None, PKG, 0, FLAG_STORAGE_CE).unwrap();
        assert!(c.prepare_app_profile(PKG, 0, 10123, "primary.prof", "/data/app/x.apk", None).unwrap());
        fs.put_file(&format!("/data/user/0/{PKG}/cache/c"), b"x", 0o600, 10123, 20123, 1);
        c.clear_app_data(None, PKG, 0, FLAG_STORAGE_CE | FLAG_CLEAR_CACHE_ONLY, r.ce_data_inode).unwrap();
        assert!(!fs.exists(&format!("/data/user/0/{PKG}/cache/c")));
        c.fixup_app_data(None, 0).unwrap();
        assert_eq!(c.get_app_size(None, &[PKG.to_string()], 0, 0, 10123, &[r.ce_data_inode], &[]).unwrap().len(), 6);
        assert_eq!(c.get_user_size(None, 0, 0, &[10123]).unwrap().len(), 6);
        assert_eq!(c.get_external_size(None, 0, 0, &[]).unwrap().len(), 6);
        assert_eq!(c.get_app_crates(None, &[PKG.to_string()], 0).unwrap(), None);
        assert_eq!(c.get_user_crates(None, 0).unwrap(), None);
        c.set_app_quota(None, 0, 10123, 1 << 20).unwrap();
        assert_eq!(c.move_ab(PKG, "/data/app/a.apk", "arm64", "/data/app/oat").unwrap_err().exception_code(), Some(EX_SERVICE_SPECIFIC));
        c.control_dexopt_blocking(false).unwrap();
        c.rmdex("/data/app/~~x/com.example.app-1/base.apk", "arm64").unwrap();
        assert_eq!(c.merge_profiles(10123, PKG, "primary.prof").unwrap(), PROFILES_ANALYSIS_DONT_OPTIMIZE_EMPTY_PROFILES);
        c.clear_app_profiles(PKG, "primary.prof").unwrap();
        c.destroy_app_profiles(PKG).unwrap();
        c.delete_reference_profile(PKG, "primary.prof").unwrap();
        c.destroy_profile_snapshot(PKG, "primary.prof").unwrap();
        c.rm_package_dir(PKG, "/data/app/~~x/com.example.app-1").unwrap();
        c.free_cache(None, 0, FLAG_FREE_CACHE_V2).unwrap();
        c.link_native_library_directory(None, PKG, "/data/app/~~x/lib/arm64", 0).unwrap();
        assert_eq!(fs.readlink(&format!("/data/user/0/{PKG}/lib")).unwrap(), "/data/app/~~x/lib/arm64");
        fs.mkdir_p("/data/app/~~x/com.example.app-1", 0o755, 1000, 1000);
        c.create_oat_dirs(PKG, "/data/app/~~x/com.example.app-1/oat", &["arm64".to_string()]).unwrap();
        fs.put_file("/data/app/~~x/com.example.app-1/base.apk", b"APK", 0o644, 1000, 1000, 1);
        fs.mkdir_p("/data/app/~~y", 0o755, 1000, 1000);
        c.link_file(PKG, "com.example.app-1/base.apk", "/data/app/~~x", "/data/app/~~y").unwrap_err(); // dest dir missing
        assert_eq!(c.delete_odex(PKG, "/data/app/~~x/com.example.app-1/base.apk", "arm64", Some("/data/app/~~x/com.example.app-1/oat")).unwrap(), 0);
        assert_eq!(c.get_odex_visibility(PKG, "/data/app/~~x/com.example.app-1/base.apk", "arm64", Some("/data/app/~~x/com.example.app-1/oat")).unwrap(), ODEX_NOT_FOUND);
        assert!(!c.reconcile_secondary_dex_file(&format!("/data/user/0/{PKG}/files/x.jar"), PKG, 10123, &["arm64".to_string()], None, FLAG_STORAGE_CE).unwrap());
        fs.mkdir_p(&format!("/data/user/0/{PKG}/files"), 0o700, 10123, 10123);
        fs.put_file(&format!("/data/user/0/{PKG}/files/x.jar"), b"abc", 0o600, 10123, 10123, 1);
        let h = c.hash_secondary_dex_file(&format!("/data/user/0/{PKG}/files/x.jar"), PKG, 10123, None, FLAG_STORAGE_CE).unwrap();
        assert_eq!(h.len(), 32);
        c.invalidate_mounts().unwrap_or(());
        assert!(!c.is_quota_supported(None).unwrap());
        fs.mkdir_p("/data/misc_ce/0/rollback", 0o700, 1000, 1000);
        fs.mkdir_p("/data/misc_de/0/rollback", 0o700, 1000, 1000);
        let ino = c.snapshot_app_data(None, PKG, 0, 5, FLAG_STORAGE_CE | FLAG_STORAGE_DE).unwrap();
        assert!(ino > 0);
        c.restore_app_data_snapshot(None, PKG, 10123, "default", 0, 5, FLAG_STORAGE_CE | FLAG_STORAGE_DE).unwrap();
        let ino = c.snapshot_app_data(None, PKG, 0, 6, FLAG_STORAGE_CE | FLAG_STORAGE_DE).unwrap();
        c.destroy_app_data_snapshot(None, PKG, 0, ino, 6, FLAG_STORAGE_CE | FLAG_STORAGE_DE).unwrap();
        c.destroy_ce_snapshots_not_specified(None, 0, &[]).unwrap();
        c.try_mount_data_mirror(None).unwrap_err();
        c.on_private_volume_removed(None).unwrap();
        c.migrate_legacy_obb_data().unwrap();
        c.cleanup_invalid_package_dirs(None, 0, FLAG_STORAGE_CE | FLAG_STORAGE_DE).unwrap();
        c.destroy_app_data(None, PKG, 0, FLAG_STORAGE_CE | FLAG_STORAGE_DE, 0).unwrap();
        c.destroy_user_data(None, 0, FLAG_STORAGE_DE).unwrap();
        // moveCompleteApp with a missing source fails
        assert!(c.move_complete_app(None, Some("U"), PKG, 10123, "default", 34, "/data/app/~~x/gone").is_err());
        // dexopt: a missing input file is a service specific error with code -1 (the tool never runs)
        let mut a = DexoptArgs {
            apk_path: "/data/app/~~x/com.example.app-1/gone.apk".into(),
            uid: 10123,
            package_name: PKG.into(),
            instruction_set: "arm64".into(),
            dexopt_needed: DEX2OAT_FROM_SCRATCH,
            output_path: None,
            dex_flags: 0,
            compiler_filter: "speed".into(),
            ..Default::default()
        };
        let e = c.dexopt(&a).unwrap_err();
        assert!(matches!(&e, Status::ServiceSpecific { code: -1, message } if message.contains("cannot open")), "{e:?}");
        // controlDexOptBlocking(true): dexopt then reports "cancelled" without an error
        c.control_dexopt_blocking(true).unwrap();
        a.dex_flags = DEXOPT_BOOTCOMPLETE;
        assert_eq!(c.dexopt(&a).unwrap(), false);
        // fs-verity: a null token
        assert_eq!(c.enable_fsverity(None, "/x", PKG).unwrap_err().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
    });
}

#[test]
fn unprivileged_callers_are_refused_but_the_open_methods_answer() {
    let c = client_for(skeleton());
    for uid in [10123u32, 2000, 1001] {
        as_uid(uid, || {
            let e = c.set_first_boot().unwrap_err();
            assert_eq!(e, Status::Exception { code: EX_SECURITY, message: format!("UID {uid} is not expected UID 1000") });
            assert_eq!(c.destroy_user_data(None, 0, 3).unwrap_err().exception_code(), Some(EX_SECURITY));
            assert!(!c.is_quota_supported(None).unwrap());
            c.control_dexopt_blocking(false).unwrap();
            c.cleanup_invalid_package_dirs(None, 0, 0).unwrap();
        });
    }
    as_uid(0, || c.set_first_boot().unwrap());
    as_uid(1000, || c.set_first_boot().unwrap());
}

// ---- the request bytes, from IInstalld.aidl ----------------------------------------------------

/// A service that records every request and answers with an OK header (+ `reply_body`).
fn recorder(reply_body: impl Fn(&mut Parcel) + Send + Sync + 'static) -> (InstalldClient, Arc<Mutex<Vec<(u32, Vec<u8>)>>>) {
    let seen: Arc<Mutex<Vec<(u32, Vec<u8>)>>> = Arc::new(Mutex::new(vec![]));
    let s2 = seen.clone();
    let svc = FnService {
        descriptor: DESCRIPTOR.to_string(),
        f: move |c: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32| {
            assert!(data.enforce_interface(DESCRIPTOR));
            let pos = data.data_position();
            s2.lock().unwrap().push((c, data.data()[pos..].to_vec()));
            Status::write_ok(reply);
            reply_body(reply);
            OK
        },
    };
    (InstalldClient::new(SpIBinder::new_local(svc)), seen)
}

fn le(v: &[i32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn s16(s: &str) -> Vec<u8> {
    // String16: length in UTF-16 units, the units, a NUL, padded to 4 bytes
    let mut b = (s.len() as i32).to_le_bytes().to_vec();
    for c in s.encode_utf16() {
        b.extend_from_slice(&c.to_le_bytes());
    }
    b.extend_from_slice(&[0, 0]);
    while b.len() % 4 != 0 {
        b.push(0);
    }
    b
}

#[test]
fn request_bytes_of_the_simple_methods() {
    let (c, seen) = recorder(|_| {});
    // createUserData(@nullable uuid, userId, userSerial, flags): null string = -1
    c.create_user_data(None, 10, 11, 3).unwrap();
    // destroyAppData(uuid, pkg, userId, flags, long ceDataInode)
    c.destroy_app_data(Some("6ab2-1234"), "a.b", 0, 3, 0x1_0000_0002).unwrap();
    // setAppQuota(uuid, userId, appId, long)
    c.set_app_quota(None, 0, 10001, -5).unwrap();
    let v = seen.lock().unwrap();
    assert_eq!(v[0].0, 1);
    assert_eq!(v[0].1, [le(&[-1, 10, 11, 3])].concat());
    assert_eq!(v[1].0, 10);
    let mut want = s16("6ab2-1234");
    want.extend(s16("a.b"));
    want.extend(le(&[0, 3]));
    want.extend(0x1_0000_0002i64.to_le_bytes());
    assert_eq!(v[1].1, want);
    assert_eq!(v[2].0, 17);
    let mut want = le(&[-1, 0, 10001]);
    want.extend((-5i64).to_le_bytes());
    assert_eq!(v[2].1, want);
}

#[test]
fn request_bytes_of_arrays_booleans_and_parcelables() {
    let (c, seen) = recorder(|r| {
        // getAppSize reply: long[]
        r.write_i64_array(Some(&[1, 2, 3, 4, 5, 6]));
    });
    let sizes = c.get_app_size(None, &["a.b".to_string()], 0, 0, 10001, &[7], &["/c".to_string()]).unwrap();
    assert_eq!(sizes, vec![1, 2, 3, 4, 5, 6]);
    let (code, bytes) = seen.lock().unwrap()[0].clone();
    assert_eq!(code, 12);
    let mut want = le(&[-1]); // uuid null
    want.extend(le(&[1])); // String[] of one
    want.extend(s16("a.b"));
    want.extend(le(&[0, 0, 10001]));
    want.extend(le(&[1])); // long[] of one
    want.extend(7i64.to_le_bytes());
    want.extend(le(&[1]));
    want.extend(s16("/c"));
    assert_eq!(bytes, want);

    // createAppData(CreateAppDataArgs): non-null flag 1, size prefix, fields
    let (c, seen) = recorder(|r| {
        r.write_i32(1);
        let s = r.begin_parcelable();
        r.write_i64(9);
        r.write_i64(-1);
        r.write_i32(0);
        r.write_str16("");
        r.end_parcelable(s);
    });
    let res = c
        .create_app_data(&CreateAppDataArgs {
            uuid: None,
            package_name: "a.b".into(),
            user_id: 0,
            flags: 3,
            app_id: 10001,
            previous_app_id: 0,
            se_info: "x".into(),
            target_sdk_version: 34,
        })
        .unwrap();
    assert_eq!((res.ce_data_inode, res.de_data_inode), (9, -1));
    let (code, bytes) = seen.lock().unwrap()[0].clone();
    assert_eq!(code, 4);
    let mut body = le(&[-1]);
    body.extend(s16("a.b"));
    body.extend(le(&[0, 3, 10001, 0]));
    body.extend(s16("x"));
    body.extend(le(&[34]));
    let mut want = le(&[1, (body.len() + 4) as i32]);
    want.extend(body);
    assert_eq!(bytes, want);

    // reconcile + booleans: dexopt(.., boolean downgrade ..) writes a 4-byte bool
    let (c, seen) = recorder(|r| r.write_bool(true));
    assert!(c
        .dexopt(&DexoptArgs {
            apk_path: "/a.apk".into(),
            uid: 10001,
            package_name: "a.b".into(),
            instruction_set: "arm64".into(),
            dexopt_needed: 1,
            output_path: Some("/oat".into()),
            dex_flags: 2,
            compiler_filter: "speed".into(),
            uuid: None,
            class_loader_context: Some("PCL[]".into()),
            se_info: None,
            downgrade: true,
            target_sdk_version: 34,
            profile_name: Some("primary.prof".into()),
            dex_metadata_path: None,
            compilation_reason: Some("install".into()),
        })
        .unwrap());
    let (code, bytes) = seen.lock().unwrap()[0].clone();
    assert_eq!(code, 19);
    let mut want = s16("/a.apk");
    want.extend(le(&[10001]));
    want.extend(s16("a.b"));
    want.extend(s16("arm64"));
    want.extend(le(&[1]));
    want.extend(s16("/oat"));
    want.extend(le(&[2]));
    want.extend(s16("speed"));
    want.extend(le(&[-1])); // uuid
    want.extend(s16("PCL[]"));
    want.extend(le(&[-1])); // seInfo
    want.extend(le(&[1])); // downgrade
    want.extend(le(&[34]));
    want.extend(s16("primary.prof"));
    want.extend(le(&[-1])); // dexMetadataPath
    want.extend(s16("install"));
    assert_eq!(bytes, want);
}

#[test]
fn reply_headers_of_exceptions_as_the_client_sees_them() {
    // an exception reply: code, message, 0 (no remote stack trace), and for service specific the code
    let svc = FnService {
        descriptor: DESCRIPTOR.to_string(),
        f: |c: u32, _d: &mut Parcel, r: &mut Parcel, _f: u32| {
            match c {
                1 => Status::service_specific(13, "Failed to ensure dirs").write_header(r),
                2 => Status::illegal_argument("UUID x is malformed").write_header(r),
                _ => Status::write_ok(r),
            }
            OK
        },
    };
    let c = InstalldClient::new(SpIBinder::new_local(svc));
    assert_eq!(c.create_user_data(None, 0, 0, 1).unwrap_err(), Status::ServiceSpecific { code: 13, message: "Failed to ensure dirs".into() });
    assert_eq!(c.destroy_user_data(None, 0, 1).unwrap_err(), Status::Exception { code: EX_ILLEGAL_ARGUMENT, message: "UUID x is malformed".into() });
    c.set_first_boot().unwrap();
}
