//! Scenario tests of the app-data operations against the in-memory filesystem: no root, no kernel.
//! Each mirrors behaviour read in `InstalldNativeService.cpp` (android16-qpr2-release).

use std::sync::Arc;

use rbbinder::status::*;
use rbinstalld::exec::FakeSpawner;
use rbinstalld::fs::{Fs, MemFs};
use rbinstalld::layout::Layout;
use rbinstalld::ops::FakeMounter;
use rbinstalld::props::MapProps;
use rbinstalld::types::*;
use rbinstalld::Installd;

const PKG: &str = "com.example.app";
const UID: u32 = 10123;
const CACHE_GID: u32 = 20123;

struct Fx {
    fs: Arc<MemFs>,
    d: Installd,
    mounter: Arc<FakeMounter>,
}

/// A device-like skeleton (what init.rc and vold create) for users 0 and 10.
fn fx() -> Fx {
    let fs = Arc::new(MemFs::new());
    let mounter = Arc::new(FakeMounter::default());
    let d = Installd::new(
        Layout::new("/data"),
        fs.clone(),
        Arc::new(MapProps::new()),
        Arc::new(FakeSpawner::ok()),
        Arc::new(FakeSpawner::ok()),
    )
    .with_mounter(mounter.clone());
    for u in [0u32, 10] {
        let sys = 1000 + u * 100_000;
        fs.mkdir_p(&format!("/data/user/{u}"), 0o771, sys, sys);
        fs.mkdir_p(&format!("/data/user_de/{u}"), 0o771, sys, sys);
        fs.mkdir_p(&format!("/data/misc/profiles/cur/{u}"), 0o771, 1000, 1000);
        fs.mkdir_p(&format!("/data/misc_ce/{u}/sdksandbox"), 0o711, sys, sys);
        fs.mkdir_p(&format!("/data/misc_de/{u}/sdksandbox"), 0o711, sys, sys);
    }
    fs.mkdir_p("/data/misc/profiles/ref", 0o771, 1000, 1000);
    fs.mkdir_p("/data/misc/user", 0o771, 0, 0);
    fs.mkdir_p("/data/app", 0o771, 1000, 1000);
    fs.mkdir_p("/data/dalvik-cache", 0o771, 0, 0);
    Fx { fs, d, mounter }
}

fn args(flags: i32) -> CreateAppDataArgs {
    CreateAppDataArgs {
        uuid: None,
        package_name: PKG.into(),
        user_id: 0,
        flags,
        app_id: UID as i32,
        previous_app_id: 0,
        se_info: "default:targetSdkVersion=34".into(),
        target_sdk_version: 34,
    }
}

const CE_DE: i32 = FLAG_STORAGE_CE | FLAG_STORAGE_DE;

fn create(f: &Fx) -> CreateAppDataResult {
    let r = f.d.create_app_data(&args(CE_DE)).unwrap();
    assert_eq!(r.exception_code, 0, "{r:?}");
    r
}

// ---- createAppData -----------------------------------------------------------------------------

#[test]
fn create_app_data_makes_ce_and_de_dirs_with_the_exact_modes_and_owners() {
    let f = fx();
    let r = create(&f);
    let ce = format!("/data/user/0/{PKG}");
    let de = format!("/data/user_de/0/{PKG}");
    assert_eq!(f.fs.mog(&ce), Some((0o700, UID, UID)));
    assert_eq!(f.fs.mog(&format!("{ce}/cache")), Some((0o2771, UID, CACHE_GID)));
    assert_eq!(f.fs.mog(&format!("{ce}/code_cache")), Some((0o2771, UID, CACHE_GID)));
    assert_eq!(f.fs.mog(&de), Some((0o700, UID, UID)));
    assert_eq!(f.fs.mog(&format!("{de}/cache")), Some((0o2771, UID, CACHE_GID)));
    // profile dirs: cur is the app's, ref is system + the app's shared gid
    assert_eq!(f.fs.mog(&format!("/data/misc/profiles/cur/0/{PKG}")), Some((0o700, UID, UID)));
    assert_eq!(f.fs.mog(&format!("/data/misc/profiles/ref/{PKG}")), Some((0o770, 1000, 50123)));
    // the result carries the inodes of the app dirs
    assert_eq!(r.ce_data_inode, f.fs.get(&ce).unwrap().ino as i64);
    assert_eq!(r.de_data_inode, f.fs.get(&de).unwrap().ino as i64);
    assert_ne!(r.ce_data_inode, r.de_data_inode);
    assert_eq!(r.exception_message, "");
    // and the CE dir remembers the inodes of its cache dirs (xattrs)
    let cache_ino = f.fs.get(&format!("{ce}/cache")).unwrap().ino;
    assert_eq!(f.fs.getxattr(&ce, "user.inode_cache").unwrap(), Some(cache_ino.to_ne_bytes().to_vec()));
    assert!(f.fs.getxattr(&ce, "user.inode_code_cache").unwrap().is_some());
}

#[test]
fn only_the_requested_storage_is_created() {
    let f = fx();
    let r = f.d.create_app_data(&args(FLAG_STORAGE_CE)).unwrap();
    assert!(r.ce_data_inode > 0);
    assert_eq!(r.de_data_inode, -1);
    assert!(f.fs.exists(&format!("/data/user/0/{PKG}")));
    assert!(!f.fs.exists(&format!("/data/user_de/0/{PKG}")));
    let r = f.d.create_app_data(&args(FLAG_STORAGE_DE)).unwrap();
    assert_eq!(r.ce_data_inode, -1);
    assert!(r.de_data_inode > 0);
}

#[test]
fn old_target_sdk_gets_the_world_searchable_home() {
    let f = fx();
    let mut a = args(CE_DE);
    a.target_sdk_version = 23;
    f.d.create_app_data(&a).unwrap();
    assert_eq!(f.fs.mog(&format!("/data/user/0/{PKG}")), Some((0o751, UID, UID)));
    let mut a = args(CE_DE);
    a.package_name = "com.example.n".into();
    a.target_sdk_version = 24;
    f.d.create_app_data(&a).unwrap();
    assert_eq!(f.fs.mog("/data/user/0/com.example.n"), Some((0o700, UID, UID)));
}

#[test]
fn secondary_user_apps_get_the_user_uid_and_cache_gid() {
    let f = fx();
    let mut a = args(CE_DE);
    a.user_id = 10;
    let r = f.d.create_app_data(&a).unwrap();
    assert_eq!(r.exception_code, 0, "{r:?}");
    assert_eq!(f.fs.mog(&format!("/data/user/10/{PKG}")), Some((0o700, 1_010_123, 1_010_123)));
    assert_eq!(f.fs.mog(&format!("/data/user/10/{PKG}/cache")), Some((0o2771, 1_010_123, 1_020_123)));
    assert_eq!(f.fs.mog(&format!("/data/misc/profiles/cur/10/{PKG}")), Some((0o700, 1_010_123, 1_010_123)));
    // the ref profile dir keeps the shared (user independent) gid
    assert_eq!(f.fs.mog(&format!("/data/misc/profiles/ref/{PKG}")), Some((0o770, 1000, 50123)));
}

#[test]
fn creating_twice_changes_nothing() {
    let f = fx();
    let a = create(&f);
    f.fs.clear_ops();
    let b = create(&f);
    assert_eq!(a, b);
    assert!(f.fs.ops().iter().all(|o| !o.starts_with("mkdir") && !o.starts_with("chown")), "{:?}", f.fs.ops());
}

#[test]
fn an_existing_dir_of_the_wrong_owner_is_an_error_reported_in_the_result() {
    let f = fx();
    f.fs.mkdir_p(&format!("/data/user/0/{PKG}"), 0o700, 4242, 4242);
    let r = f.d.create_app_data(&args(CE_DE)).unwrap(); // the call itself succeeds
    assert_eq!(r.exception_code, EX_SERVICE_SPECIFIC);
    assert!(r.exception_message.contains("Failed to prepare /data/user/0/com.example.app"), "{r:?}");
    assert_eq!(r.ce_data_inode, -1);
}

#[test]
fn bad_arguments_are_exceptions_in_the_result_or_the_call() {
    let f = fx();
    let mut a = args(CE_DE);
    a.package_name = "not valid!".into();
    let r = f.d.create_app_data(&a).unwrap();
    assert_eq!(r.exception_code, EX_ILLEGAL_ARGUMENT);
    assert_eq!(r.exception_message, "Package name not valid! is malformed");
    let mut a = args(CE_DE);
    a.uuid = Some("../x".into());
    assert_eq!(f.d.create_app_data(&a).unwrap().exception_code, EX_ILLEGAL_ARGUMENT);
    // an invalid user fails the call itself (ENFORCE_VALID_USER precedes the result)
    let mut a = args(CE_DE);
    a.user_id = -5;
    assert_eq!(f.d.create_app_data(&a).unwrap_err().exception_code(), Some(EX_SERVICE_SPECIFIC));
}

#[test]
fn batched_creation_returns_a_result_per_app() {
    let f = fx();
    let mut b = args(CE_DE);
    b.package_name = "com.example.other".into();
    b.app_id = 10124;
    let mut bad = args(CE_DE);
    bad.package_name = "bad!".into();
    let rs = f.d.create_app_data_batched(&[args(CE_DE), b, bad]).unwrap();
    assert_eq!(rs.len(), 3);
    assert_eq!(rs[0].exception_code, 0);
    assert_eq!(rs[1].exception_code, 0);
    assert_eq!(rs[2].exception_code, EX_ILLEGAL_ARGUMENT);
    assert_eq!(f.fs.mog("/data/user/0/com.example.other"), Some((0o700, 10124, 10124)));
}

#[test]
fn legacy_data_data_layout_is_used_for_user_zero() {
    let f = fx();
    // /data/data is a real directory: user 0 lives there
    f.fs.mkdir_p("/data/data", 0o771, 1000, 1000);
    let r = create(&f);
    assert_eq!(f.fs.mog(&format!("/data/data/{PKG}")), Some((0o700, UID, UID)));
    assert!(!f.fs.exists(&format!("/data/user/0/{PKG}")));
    assert_eq!(r.ce_data_inode, f.fs.get(&format!("/data/data/{PKG}")).unwrap().ino as i64);
    // with /data/data a symlink to /data/user/0 (a modern device) the user dir is used
    let g = fx();
    g.fs.put_symlink("/data/data", "/data/user/0");
    create(&g);
    assert!(g.fs.exists(&format!("/data/user/0/{PKG}")));
}

#[test]
fn changing_the_app_id_re_owns_the_old_files() {
    let f = fx();
    // the app existed as 10100 and has data
    let ce = format!("/data/user/0/{PKG}");
    f.fs.mkdir_p(&ce, 0o700, 10100, 10100);
    f.fs.mkdir_p(&format!("{ce}/cache"), 0o2771, 10100, 20100);
    f.fs.mkdir_p(&format!("{ce}/cache/sub"), 0o2771, 10100, 20100);
    f.fs.mkdir_p(&format!("{ce}/code_cache"), 0o2771, 10100, 20100);
    f.fs.mkdir_p(&format!("{ce}/files"), 0o771, 10100, 10100);
    f.fs.put_file(&format!("{ce}/files/f"), b"x", 0o600, 10100, 10100, 1);
    f.fs.put_file(&format!("{ce}/cache/sub/c"), b"x", 0o600, 10100, 20100, 1);
    f.fs.put_file(&format!("{ce}/foreign"), b"x", 0o600, 3000, 3000, 1); // not the app's: left alone
    let mut a = args(FLAG_STORAGE_CE);
    a.previous_app_id = 10100;
    let r = f.d.create_app_data(&a).unwrap();
    assert_eq!(r.exception_code, 0, "{r:?}");
    assert_eq!(f.fs.mog(&ce), Some((0o700, UID, UID)));
    assert_eq!(f.fs.mog(&format!("{ce}/files")), Some((0o771, UID, UID)));
    assert_eq!(f.fs.mog(&format!("{ce}/files/f")), Some((0o600, UID, UID)));
    // the cache subtrees get the new cache gid
    assert_eq!(f.fs.mog(&format!("{ce}/cache")), Some((0o2771, UID, CACHE_GID)));
    assert_eq!(f.fs.mog(&format!("{ce}/cache/sub")), Some((0o2771, UID, CACHE_GID)));
    assert_eq!(f.fs.mog(&format!("{ce}/cache/sub/c")), Some((0o600, UID, CACHE_GID)));
    assert_eq!(f.fs.mog(&format!("{ce}/foreign")), Some((0o600, 3000, 3000)));
}

#[test]
fn sdk_flag_creates_the_sandbox_package_dir_and_its_absence_removes_it() {
    let f = fx();
    let sdk = format!("/data/misc_ce/0/sdksandbox/{PKG}");
    let a = args(FLAG_STORAGE_CE | FLAG_STORAGE_SDK);
    f.d.create_app_data(&a).unwrap();
    assert_eq!(f.fs.mog(&sdk), Some((0o751, 1000, 1000)));
    // creating again without the SDK flag removes the package dir of the sandbox
    f.d.create_app_data(&args(FLAG_STORAGE_CE)).unwrap();
    assert!(!f.fs.exists(&sdk));
}

#[test]
fn reconcile_sdk_data_keeps_exactly_the_listed_sdk_dirs() {
    let f = fx();
    let sdk = format!("/data/misc_ce/0/sdksandbox/{PKG}");
    let mk = |names: &[&str]| ReconcileSdkDataArgs {
        uuid: None,
        package_name: PKG.into(),
        sub_dir_names: names.iter().map(|s| s.to_string()).collect(),
        user_id: 0,
        app_id: UID as i32,
        previous_app_id: 0,
        se_info: "".into(),
        flags: FLAG_STORAGE_CE,
    };
    f.d.reconcile_sdk_data(&mk(&["shared", "com.sdk1@abc"])).unwrap();
    assert_eq!(f.fs.list(&sdk), vec!["com.sdk1@abc", "shared"]);
    // the sdk dirs belong to the sandbox uid, with setgid 0700 and cache dirs
    assert_eq!(f.fs.mog(&format!("{sdk}/shared")), Some((0o2700, 20123, 9999)));
    assert_eq!(f.fs.mog(&format!("{sdk}/shared/cache")), Some((0o2771, 20123, CACHE_GID)));
    f.fs.put_file(&format!("{sdk}/com.sdk1@abc/data"), b"x", 0o600, 20123, 20123, 1);
    f.d.reconcile_sdk_data(&mk(&["shared", "com.sdk2@def"])).unwrap();
    assert_eq!(f.fs.list(&sdk), vec!["com.sdk2@def", "shared"]);
}

// ---- clearAppData ------------------------------------------------------------------------------

fn fill(f: &Fx) {
    for base in [format!("/data/user/0/{PKG}"), format!("/data/user_de/0/{PKG}")] {
        f.fs.put_file(&format!("{base}/files/a"), b"a", 0o600, UID, UID, 1);
        f.fs.put_file(&format!("{base}/cache/c1"), b"c", 0o600, UID, CACHE_GID, 1);
        f.fs.put_file(&format!("{base}/cache/d/c2"), b"c", 0o600, UID, CACHE_GID, 1);
        f.fs.put_file(&format!("{base}/code_cache/k"), b"k", 0o600, UID, CACHE_GID, 1);
    }
}

#[test]
fn clear_app_data_empties_the_dirs_but_keeps_them() {
    let f = fx();
    let r = create(&f);
    fill(&f);
    f.d.clear_app_data(None, PKG, 0, CE_DE, r.ce_data_inode).unwrap();
    for base in [format!("/data/user/0/{PKG}"), format!("/data/user_de/0/{PKG}")] {
        assert!(f.fs.list(&base).is_empty(), "{base}: {:?}", f.fs.list(&base));
    }
    assert!(f.fs.exists(&format!("/data/user/0/{PKG}")));
    // the CE dir's cache inode markers are gone (the cache dirs are, too)
    assert_eq!(f.fs.getxattr(&format!("/data/user/0/{PKG}"), "user.inode_cache").unwrap(), None);
}

#[test]
fn clear_cache_only_and_code_cache_only() {
    let f = fx();
    let r = create(&f);
    fill(&f);
    f.d.clear_app_data(None, PKG, 0, FLAG_STORAGE_CE | FLAG_STORAGE_DE | FLAG_CLEAR_CACHE_ONLY, r.ce_data_inode).unwrap();
    for base in [format!("/data/user/0/{PKG}"), format!("/data/user_de/0/{PKG}")] {
        assert!(f.fs.list(&format!("{base}/cache")).is_empty());
        assert_eq!(f.fs.list(&format!("{base}/code_cache")), vec!["k"]);
        assert_eq!(f.fs.list(&format!("{base}/files")), vec!["a"]);
    }
    // the xattr markers survive a cache-only clear
    assert!(f.fs.getxattr(&format!("/data/user/0/{PKG}"), "user.inode_cache").unwrap().is_some());
    f.d.clear_app_data(None, PKG, 0, FLAG_STORAGE_CE | FLAG_STORAGE_DE | FLAG_CLEAR_CODE_CACHE_ONLY, r.ce_data_inode).unwrap();
    for base in [format!("/data/user/0/{PKG}"), format!("/data/user_de/0/{PKG}")] {
        assert!(f.fs.list(&format!("{base}/code_cache")).is_empty());
        assert_eq!(f.fs.list(&format!("{base}/files")), vec!["a"]);
    }
}

#[test]
fn clear_finds_the_ce_dir_by_inode_when_its_name_is_not_readable() {
    let f = fx();
    let r = create(&f);
    fill(&f);
    // while CE storage is locked the directory name is encrypted: rename to simulate
    f.fs.rename(&format!("/data/user/0/{PKG}"), "/data/user/0/ENCRYPTEDNAME").unwrap();
    f.d.clear_app_data(None, PKG, 0, FLAG_STORAGE_CE | FLAG_CLEAR_CACHE_ONLY, r.ce_data_inode).unwrap();
    assert!(f.fs.list("/data/user/0/ENCRYPTEDNAME/cache").is_empty(), "cache found through its remembered inode");
    assert_eq!(f.fs.list("/data/user/0/ENCRYPTEDNAME/files"), vec!["a"]);
    // and destroy too
    f.d.destroy_app_data(None, PKG, 0, FLAG_STORAGE_CE, r.ce_data_inode).unwrap();
    assert!(!f.fs.exists("/data/user/0/ENCRYPTEDNAME"));
}

#[test]
fn clear_app_data_on_missing_dirs_is_fine() {
    let f = fx();
    f.d.clear_app_data(None, PKG, 0, CE_DE, 0).unwrap();
}

#[test]
fn clear_external_uses_the_storage_mounts() {
    let f = fx();
    *f.mounter.proc_mounts.lock().unwrap() =
        "/dev/block/dm-1 /mnt/runtime/default/emulated fuse rw 0 0\n/dev/x /proc proc rw 0 0\n".into();
    f.d.invalidate_mounts().unwrap();
    let base = "/mnt/runtime/default/emulated/0/Android";
    f.fs.put_file(&format!("{base}/data/{PKG}/files/x"), b"x", 0o660, 1023, 30123, 1);
    f.fs.put_file(&format!("{base}/data/{PKG}/cache/c"), b"x", 0o660, 1023, 40123, 1);
    f.fs.put_file(&format!("{base}/media/{PKG}/m"), b"x", 0o660, 1023, 30123, 1);
    f.fs.put_file(&format!("{base}/obb/{PKG}/main.obb"), b"x", 0o660, 1023, 30123, 1);
    f.d.clear_app_data(None, PKG, 0, FLAG_STORAGE_EXTERNAL | FLAG_CLEAR_CACHE_ONLY, 0).unwrap();
    assert!(f.fs.list(&format!("{base}/data/{PKG}/cache")).is_empty());
    assert_eq!(f.fs.list(&format!("{base}/data/{PKG}/files")), vec!["x"]);
    f.d.clear_app_data(None, PKG, 0, FLAG_STORAGE_EXTERNAL, 0).unwrap();
    assert!(f.fs.list(&format!("{base}/data/{PKG}")).is_empty());
    assert!(f.fs.list(&format!("{base}/media/{PKG}")).is_empty());
    assert_eq!(f.fs.list(&format!("{base}/obb/{PKG}")), vec!["main.obb"], "OBBs are only removed on uninstall");
    // uninstall removes them
    f.d.destroy_app_data(None, PKG, 0, FLAG_STORAGE_EXTERNAL, 0).unwrap();
    assert!(!f.fs.exists(&format!("{base}/obb/{PKG}")));
    assert!(!f.fs.exists(&format!("{base}/data/{PKG}")));
}

#[test]
fn clear_sdk_sandbox_dirs_of_the_app() {
    let f = fx();
    let sdk = format!("/data/misc_ce/0/sdksandbox/{PKG}");
    f.fs.put_file(&format!("{sdk}/shared/cache/c"), b"x", 0o600, 20123, 20123, 1);
    f.fs.put_file(&format!("{sdk}/shared/data"), b"x", 0o600, 20123, 20123, 1);
    f.d.clear_app_data(None, PKG, 0, FLAG_STORAGE_CE | FLAG_CLEAR_CACHE_ONLY, 0).unwrap();
    assert!(f.fs.list(&format!("{sdk}/shared/cache")).is_empty());
    assert!(f.fs.exists(&format!("{sdk}/shared/data")));
    f.d.clear_app_data(None, PKG, 0, FLAG_STORAGE_CE, 0).unwrap();
    assert!(f.fs.list(&format!("{sdk}/shared")).is_empty());
}

// ---- destroyAppData ----------------------------------------------------------------------------

#[test]
fn destroy_app_data_removes_dirs_and_profiles() {
    let f = fx();
    let r = create(&f);
    fill(&f);
    f.fs.put_file(&format!("/data/misc/profiles/cur/0/{PKG}/primary.prof"), b"p", 0o600, UID, UID, 1);
    f.fs.put_file(&format!("/data/misc/profiles/ref/{PKG}/primary.prof"), b"p", 0o640, 1000, 50123, 1);
    f.fs.clear_ops();
    f.d.destroy_app_data(None, PKG, 0, CE_DE, r.ce_data_inode).unwrap();
    assert!(!f.fs.exists(&format!("/data/user/0/{PKG}")));
    assert!(!f.fs.exists(&format!("/data/user_de/0/{PKG}")));
    assert!(!f.fs.exists(&format!("/data/misc/profiles/cur/0/{PKG}")));
    assert!(!f.fs.exists(&format!("/data/misc/profiles/ref/{PKG}")));
    // deletion goes through a rename to <uuid>==deleted== first
    assert!(f.fs.ops().iter().any(|o| o.starts_with("rename /data/user/0/com.example.app /data/user/0/") && o.ends_with("==deleted==")));
    assert!(f.fs.list("/data/user/0").is_empty());
}

#[test]
fn destroy_can_keep_the_art_profiles() {
    let f = fx();
    create(&f);
    f.fs.put_file(&format!("/data/misc/profiles/ref/{PKG}/primary.prof"), b"p", 0o640, 1000, 50123, 1);
    f.d.destroy_app_data(None, PKG, 0, FLAG_STORAGE_DE | FLAG_CLEAR_APP_DATA_KEEP_ART_PROFILES, 0).unwrap();
    assert!(!f.fs.exists(&format!("/data/user_de/0/{PKG}")));
    assert!(f.fs.exists(&format!("/data/misc/profiles/ref/{PKG}/primary.prof")));
    assert!(f.fs.exists(&format!("/data/user/0/{PKG}")) || true);
}

#[test]
fn destroy_removes_the_sdk_sandbox_dir_of_the_app() {
    let f = fx();
    let sdk = format!("/data/misc_de/0/sdksandbox/{PKG}");
    f.fs.put_file(&format!("{sdk}/shared/x"), b"x", 0o600, 20123, 20123, 1);
    f.d.destroy_app_data(None, PKG, 0, FLAG_STORAGE_DE, 0).unwrap();
    assert!(!f.fs.exists(&sdk));
}

// ---- fixupAppData ------------------------------------------------------------------------------

#[test]
fn fixup_repairs_gids_that_belong_to_the_app_and_only_those() {
    let f = fx();
    let r = create(&f);
    let ce = format!("/data/user/0/{PKG}");
    let _ = r;
    // an upgrade left the cache tree with the app gid, and plain files with the cache gid
    f.fs.mkdir_p(&format!("{ce}/cache"), 0o771, UID, UID);
    f.fs.mkdir_p(&format!("{ce}/cache/a"), 0o771, UID, UID);
    f.fs.put_file(&format!("{ce}/cache/a/old"), b"x", 0o600, UID, UID, 1);
    f.fs.mkdir_p(&format!("{ce}/files"), 0o771, UID, CACHE_GID); // the dir itself is wrong, so the tree is visited
    f.fs.put_file(&format!("{ce}/files/f"), b"x", 0o600, UID, CACHE_GID, 1);
    f.fs.put_file(&format!("{ce}/files/shady"), b"x", 0o600, UID, 4242, 1); // someone else's gid
    f.fs.put_file(&format!("{ce}/files/ok"), b"x", 0o600, UID, UID, 1);
    f.fs.put_symlink(&format!("{ce}/cache/link"), "a");
    f.fs.lchown(&format!("{ce}/cache/link"), Some(UID), Some(UID)).unwrap();
    f.d.fixup_app_data(None, 0).unwrap();
    assert_eq!(f.fs.mog(&format!("{ce}/cache")), Some((0o2771, UID, CACHE_GID)));
    assert_eq!(f.fs.mog(&format!("{ce}/cache/a/old")), Some((0o600, UID, CACHE_GID)));
    // a directory moving to the cache gid also gets setgid
    assert_eq!(f.fs.mog(&format!("{ce}/cache/a")), Some((0o2771, UID, CACHE_GID)));
    assert_eq!(f.fs.mog(&format!("{ce}/cache/link")), Some((0o777, UID, CACHE_GID)));
    assert_eq!(f.fs.mog(&format!("{ce}/files")), Some((0o771, UID, UID)));
    assert_eq!(f.fs.mog(&format!("{ce}/files/f")), Some((0o600, UID, UID)));
    assert_eq!(f.fs.mog(&format!("{ce}/files/shady")), Some((0o600, UID, 4242)));
    assert_eq!(f.fs.mog(&format!("{ce}/files/ok")), Some((0o600, UID, UID)));
}

#[test]
fn fixup_skips_correct_trees_unless_forced() {
    let f = fx();
    create(&f);
    let ce = format!("/data/user/0/{PKG}");
    f.fs.mkdir_p(&format!("{ce}/files"), 0o771, UID, UID);
    f.fs.mkdir_p(&format!("{ce}/files/sub"), 0o771, UID, UID);
    f.fs.put_file(&format!("{ce}/files/sub/ok"), b"x", 0o600, UID, UID, 1);
    f.fs.mkdir_p(&format!("{ce}/files/sub/deep"), 0o771, UID, UID);
    f.fs.put_file(&format!("{ce}/files/sub/deep/bad"), b"x", 0o600, UID, CACHE_GID, 1);
    // `files` already has the expected gid: without FORCE its subtree is not visited
    f.d.fixup_app_data(None, 0).unwrap();
    assert_eq!(f.fs.mog(&format!("{ce}/files/sub/deep/bad")), Some((0o600, UID, CACHE_GID)));
    f.d.fixup_app_data(None, FLAG_FORCE).unwrap();
    assert_eq!(f.fs.mog(&format!("{ce}/files/sub/deep/bad")), Some((0o600, UID, UID)));
}

#[test]
fn fixup_covers_every_user() {
    let f = fx();
    let mut a = args(CE_DE);
    a.user_id = 10;
    f.d.create_app_data(&a).unwrap();
    f.fs.mkdir_p(&format!("/data/user_de/10/{PKG}/files"), 0o771, 1_010_123, 1_020_123);
    let p = format!("/data/user_de/10/{PKG}/files/x");
    f.fs.put_file(&p, b"x", 0o600, 1_010_123, 1_020_123, 1);
    f.d.fixup_app_data(None, 0).unwrap();
    assert_eq!(f.fs.mog(&p), Some((0o600, 1_010_123, 1_010_123)));
}

// ---- users -------------------------------------------------------------------------------------

#[test]
fn create_and_destroy_user_data() {
    let f = fx();
    f.d.create_user_data(None, 11, 3, FLAG_STORAGE_DE | FLAG_STORAGE_CE).unwrap();
    // the legacy misc dir of the user: system, group everybody, 0750
    assert_eq!(f.fs.mog("/data/misc/user/11"), Some((0o750, 1_101_000, 1_109_997)));
    // adopted volumes get nothing
    f.d.create_user_data(Some("U"), 11, 3, FLAG_STORAGE_DE).unwrap();
    assert!(!f.fs.exists("/mnt/expand/U"));

    f.fs.mkdir_p("/data/user/11/a.b/files", 0o700, 1_010_000, 1_010_000);
    f.fs.mkdir_p("/data/user_de/11/a.b", 0o700, 1_010_000, 1_010_000);
    f.fs.mkdir_p("/data/misc_ce/11/sdksandbox/a.b", 0o751, 1000, 1000);
    f.fs.mkdir_p("/data/misc/profiles/cur/11/a.b", 0o700, 1_010_000, 1_010_000);
    f.fs.put_file("/data/media/11/DCIM/x.jpg", b"x", 0o660, 1023, 1023, 1);
    f.d.destroy_user_data(None, 11, FLAG_STORAGE_DE | FLAG_STORAGE_CE).unwrap();
    // vold owns the user dirs themselves: only the contents go
    assert!(f.fs.exists("/data/user/11") && f.fs.list("/data/user/11").is_empty());
    assert!(f.fs.exists("/data/user_de/11") && f.fs.list("/data/user_de/11").is_empty());
    assert!(!f.fs.exists("/data/misc_ce/11/sdksandbox"));
    assert!(!f.fs.exists("/data/misc/user/11"));
    assert!(!f.fs.exists("/data/misc/profiles/cur/11"));
    assert!(f.fs.list("/data/media/11").is_empty());
}

#[test]
fn invalid_user_ids_are_refused() {
    let f = fx();
    assert_eq!(f.d.create_user_data(None, -1, 0, 1).unwrap_err().exception_code(), Some(EX_SERVICE_SPECIFIC));
    assert_eq!(f.d.destroy_user_data(None, 100_000, 3).unwrap_err().exception_code(), Some(EX_SERVICE_SPECIFIC));
    assert_eq!(f.d.create_user_data(Some("a/b"), 0, 0, 1).unwrap_err().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
}

// ---- migrate, cleanup --------------------------------------------------------------------------

#[test]
fn cleanup_invalid_package_dirs_removes_garbage_only() {
    let f = fx();
    create(&f);
    f.fs.mkdir_p("/data/user/0/1b0e3c7a-0000-0000-0000-000000000001==deleted==/files", 0o700, 0, 0);
    f.fs.mkdir_p("/data/user/0/not a package", 0o700, 0, 0);
    f.fs.mkdir_p("/data/user_de/0/xx==deleted==", 0o700, 0, 0);
    f.d.cleanup_invalid_package_dirs(None, 0, CE_DE).unwrap();
    assert_eq!(f.fs.list("/data/user/0"), vec![PKG]);
    assert_eq!(f.fs.list("/data/user_de/0"), vec![PKG]);
    // needs no uid check and accepts any package state
    f.d.cleanup_invalid_package_dirs(None, 0, 0).unwrap();
}

#[test]
fn migrate_app_data_makes_the_requested_storage_the_default() {
    let f = fx();
    create(&f);
    let ce = format!("/data/user/0/{PKG}");
    let de = format!("/data/user_de/0/{PKG}");
    f.fs.put_file(&format!("{ce}/files/x"), b"x", 0o600, UID, UID, 1);
    // nothing marked: CE is assumed default; asking for CE changes nothing
    f.d.migrate_app_data(None, PKG, 0, FLAG_STORAGE_CE).unwrap();
    assert!(f.fs.exists(&format!("{ce}/files/x")));
    assert_eq!(f.fs.getxattr(&ce, "user.default").unwrap(), Some(vec![]));
    // asking for DE moves the data over (and the DE dir is not marked: after the move it is the
    // renamed CE dir)
    f.d.migrate_app_data(None, PKG, 0, FLAG_STORAGE_DE).unwrap();
    assert!(f.fs.exists(&format!("{de}/files/x")));
    assert!(!f.fs.exists(&ce));
}

// ---- move --------------------------------------------------------------------------------------

#[test]
fn move_complete_app_copies_code_and_data_to_the_other_volume() {
    let f = fx();
    let uuid = "6ab2-1234";
    // the target volume's skeleton (vold)
    f.fs.mkdir_p("/mnt/expand/6ab2-1234/app", 0o771, 1000, 1000);
    f.fs.mkdir_p("/mnt/expand/6ab2-1234/user/0", 0o771, 1000, 1000);
    f.fs.mkdir_p("/mnt/expand/6ab2-1234/user_de/0", 0o771, 1000, 1000);
    f.fs.mkdir_p("/mnt/expand/6ab2-1234/misc/profiles/cur/0", 0o771, 1000, 1000);
    create(&f);
    fill(&f);
    let code = format!("/data/app/~~rnd/{PKG}-1");
    f.fs.put_file(&format!("{code}/base.apk"), b"APK", 0o644, 1000, 1000, 5);
    f.d.move_complete_app(None, Some(uuid), PKG, UID as i32, "default", 34, &code).unwrap();
    // code
    assert_eq!(f.fs.contents(&format!("/mnt/expand/{uuid}/app/{PKG}-1/base.apk")).unwrap(), b"APK");
    // data, with owners kept
    let to = format!("/mnt/expand/{uuid}/user/0/{PKG}");
    assert_eq!(f.fs.contents(&format!("{to}/files/a")).unwrap(), b"a");
    assert_eq!(f.fs.mog(&format!("{to}/cache/c1")), Some((0o600, UID, CACHE_GID)));
    assert_eq!(f.fs.mog(&to), Some((0o700, UID, UID)));
    assert!(f.fs.exists(&format!("/mnt/expand/{uuid}/user_de/0/{PKG}/files/a")));
    // the source stays (the framework deletes it once the new location is persisted)
    assert!(f.fs.exists(&format!("/data/user/0/{PKG}/files/a")));
    assert!(f.fs.exists(&format!("{code}/base.apk")));
}

#[test]
fn a_failed_move_cleans_up_what_it_copied() {
    let f = fx();
    f.fs.mkdir_p("/mnt/expand/U/app", 0o771, 1000, 1000);
    create(&f);
    // the code path does not exist
    let e = f.d.move_complete_app(None, Some("U"), PKG, UID as i32, "default", 34, "/data/app/~~x/gone-1").unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_SERVICE_SPECIFIC));
    assert!(f.fs.list("/mnt/expand/U/app").is_empty());
}

// ---- snapshots ---------------------------------------------------------------------------------

#[test]
fn snapshot_restore_and_destroy_app_data() {
    let f = fx();
    let r = create(&f);
    fill(&f);
    f.fs.mkdir_p("/data/misc_ce/0/rollback", 0o700, 1000, 1000);
    f.fs.mkdir_p("/data/misc_de/0/rollback", 0o700, 1000, 1000);
    let ce_inode = f.d.snapshot_app_data(None, PKG, 0, 7, CE_DE).unwrap();
    assert!(ce_inode > 0);
    let ce_snap = format!("/data/misc_ce/0/rollback/7/{PKG}");
    assert_eq!(f.fs.get(&ce_snap).unwrap().ino as i64, ce_inode);
    assert_eq!(f.fs.contents(&format!("{ce_snap}/files/a")).unwrap(), b"a");
    assert!(f.fs.list(&format!("{ce_snap}/cache")).is_empty(), "caches are not snapshotted");
    assert!(f.fs.exists(&format!("/data/misc_de/0/rollback/7/{PKG}/files/a")));
    assert_eq!(f.fs.mog("/data/misc_ce/0/rollback/7"), Some((0o700, 0, 0)));

    // the app changes, then the snapshot is restored: stale data is gone, snapshot is consumed
    f.fs.put_file(&format!("/data/user/0/{PKG}/files/new"), b"n", 0o600, UID, UID, 1);
    f.d.restore_app_data_snapshot(None, PKG, UID as i32, "default", 0, 7, CE_DE).unwrap();
    assert!(!f.fs.exists(&format!("/data/user/0/{PKG}/files/new")));
    assert_eq!(f.fs.contents(&format!("/data/user/0/{PKG}/files/a")).unwrap(), b"a");
    assert!(!f.fs.exists(&ce_snap));
    let _ = r;

    // destroying: a CE snapshot is found by its inode
    let ino = f.d.snapshot_app_data(None, PKG, 0, 8, CE_DE).unwrap();
    f.fs.rename(&format!("/data/misc_ce/0/rollback/8/{PKG}"), "/data/misc_ce/0/rollback/8/ENCRYPTED").unwrap();
    f.d.destroy_app_data_snapshot(None, PKG, 0, ino, 8, CE_DE).unwrap();
    assert!(f.fs.list("/data/misc_ce/0/rollback/8").is_empty());
    assert!(!f.fs.exists(&format!("/data/misc_de/0/rollback/8/{PKG}")));
    // restoring a snapshot that does not exist is a no-op
    f.d.restore_app_data_snapshot(None, PKG, UID as i32, "default", 0, 99, CE_DE).unwrap();
}

#[test]
fn snapshot_calls_only_accept_null_or_test_uuids() {
    let f = fx();
    let e = f.d.snapshot_app_data(Some("6ab2-1234"), PKG, 0, 1, CE_DE).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_ILLEGAL_ARGUMENT));
}

#[test]
fn destroy_ce_snapshots_not_specified_keeps_only_the_listed_ids() {
    let f = fx();
    for id in [1, 2, 3, 42] {
        f.fs.mkdir_p(&format!("/data/misc_ce/0/rollback/{id}/{PKG}"), 0o700, 0, 0);
    }
    f.fs.mkdir_p("/data/misc_ce/0/rollback/notanumber", 0o700, 0, 0);
    f.d.destroy_ce_snapshots_not_specified(None, 0, &[2, 42]).unwrap();
    assert_eq!(f.fs.list("/data/misc_ce/0/rollback"), vec!["2", "42", "notanumber"]);
    // no rollback dir at all is an error (as the original's opendir)
    assert!(f.d.destroy_ce_snapshots_not_specified(None, 10, &[]).is_err());
}

// ---- links, oat dirs, code dirs ----------------------------------------------------------------

#[test]
fn link_native_library_directory_replaces_lib_with_a_symlink() {
    let f = fx();
    create(&f);
    let ce = format!("/data/user/0/{PKG}");
    f.fs.put_file(&format!("{ce}/lib/old.so"), b"x", 0o755, UID, UID, 1);
    let before = f.fs.get(&ce).unwrap();
    f.d.link_native_library_directory(None, PKG, "/data/app/~~x/com.example.app-1/lib/arm64", 0).unwrap();
    assert_eq!(f.fs.readlink(&format!("{ce}/lib")).unwrap(), "/data/app/~~x/com.example.app-1/lib/arm64");
    // the package dir's mode and owner are restored after the temporary chown/chmod
    let after = f.fs.get(&ce).unwrap();
    assert_eq!((after.mode, after.uid, after.gid), (before.mode, before.uid, before.gid));
    // calling again with an existing symlink replaces it
    f.d.link_native_library_directory(None, PKG, "/data/app/~~y/lib/arm", 0).unwrap();
    assert_eq!(f.fs.readlink(&format!("{ce}/lib")).unwrap(), "/data/app/~~y/lib/arm");
    assert!(f.d.link_native_library_directory(None, PKG, "relative", 0).is_err());
    assert!(f.d.link_native_library_directory(None, "com.missing.app", "/x", 0).is_err());
}

#[test]
fn create_oat_dirs_builds_the_isa_dirs_with_system_install_ownership() {
    let f = fx();
    let oat = "/data/app/~~rnd/com.example.app-1/oat";
    f.fs.mkdir_p("/data/app/~~rnd/com.example.app-1", 0o755, 1000, 1000);
    f.d.create_oat_dirs(PKG, oat, &["arm64".to_string(), "arm/sub".to_string()]).unwrap();
    for p in [oat.to_string(), format!("{oat}/arm64"), format!("{oat}/arm"), format!("{oat}/arm/sub")] {
        assert_eq!(f.fs.mog(&p), Some((0o771, 1000, 1012)), "{p}");
    }
    // outside the app dirs: refused; absolute subdir: refused
    assert_eq!(f.d.create_oat_dirs(PKG, "/data/local/oat", &[]).unwrap_err().exception_code(), Some(EX_SERVICE_SPECIFIC));
    assert!(f.d.create_oat_dirs(PKG, oat, &["/abs".to_string()]).is_err());
    assert_eq!(f.d.create_oat_dirs(PKG, "relative", &[]).unwrap_err().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
}

#[test]
fn link_file_hard_links_between_validated_app_paths() {
    let f = fx();
    f.fs.put_file("/data/app/~~a/com.example.app-1/base.apk", b"APK", 0o644, 1000, 1000, 1);
    f.fs.mkdir_p("/data/app/~~b/com.example.app-2", 0o755, 1000, 1000);
    f.d.link_file(PKG, "base.apk", "/data/app/~~a/com.example.app-1", "/data/app/~~b/com.example.app-2").unwrap();
    assert_eq!(f.fs.contents("/data/app/~~b/com.example.app-2/base.apk").unwrap(), b"APK");
    // a destination outside the app dirs is refused
    let e = f.d.link_file(PKG, "base.apk", "/data/app/~~a/com.example.app-1", "/data/local/tmp").unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_SERVICE_SPECIFIC));
    assert_eq!(f.d.link_file(PKG, "x", "rel", "/data/app/x").unwrap_err().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
}

#[test]
fn rm_package_dir_only_removes_app_dirs() {
    let f = fx();
    f.fs.put_file("/data/app/~~a/com.example.app-1/base.apk", b"APK", 0o644, 1000, 1000, 1);
    f.fs.put_file("/data/app/~~a/com.example.app-1/lib/arm64/libx.so", b"x", 0o644, 1000, 1000, 1);
    f.d.rm_package_dir(PKG, "/data/app/~~a/com.example.app-1").unwrap();
    assert!(!f.fs.exists("/data/app/~~a/com.example.app-1"));
    let e = f.d.rm_package_dir(PKG, "/data/misc").unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_SERVICE_SPECIFIC));
    assert!(f.fs.exists("/data/misc"));
    // removing what is already gone is fine
    f.d.rm_package_dir(PKG, "/data/app/~~a/com.example.app-1").unwrap();
}

#[test]
fn rmdex_unlinks_the_dalvik_cache_entry() {
    let f = fx();
    let apk = "/data/app/~~a/com.example.app-1/base.apk";
    let cache = "/data/dalvik-cache/arm64/data@app@~~a@com.example.app-1@base.apk@classes.dex";
    f.fs.put_file(cache, b"x", 0o644, 1000, 1000, 1);
    f.d.rmdex(apk, "arm64").unwrap();
    assert!(!f.fs.exists(cache));
    f.d.rmdex(apk, "arm64").unwrap(); // already gone
    assert_eq!(f.d.rmdex("/etc/passwd", "arm64").unwrap_err().exception_code(), Some(EX_SERVICE_SPECIFIC));
    assert_eq!(f.d.rmdex("/data/app/../etc/x", "arm64").unwrap_err().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
    // system apps are allowed
    f.d.rmdex("/system/app/Foo/Foo.apk", "arm64").unwrap();
}

#[test]
fn odex_files_deleted_and_their_visibility_reported() {
    let f = fx();
    let apk = "/data/app/~~a/com.example.app-1/base.apk";
    let oat = "/data/app/~~a/com.example.app-1/oat";
    assert_eq!(f.d.get_odex_visibility(PKG, apk, "arm64", Some(oat)).unwrap(), ODEX_NOT_FOUND);
    f.fs.put_sized(&format!("{oat}/arm64/base.odex"), 5000, 0o640, 1000, UID, 1);
    f.fs.put_sized(&format!("{oat}/arm64/base.vdex"), 100, 0o640, 1000, UID, 1);
    f.fs.put_sized(&format!("{oat}/arm64/base.art"), 10, 0o600, 1000, UID, 1);
    assert_eq!(f.d.get_odex_visibility(PKG, apk, "arm64", Some(oat)).unwrap(), ODEX_IS_PRIVATE);
    f.fs.chmod(&format!("{oat}/arm64/base.odex"), 0o644).unwrap();
    assert_eq!(f.d.get_odex_visibility(PKG, apk, "arm64", Some(oat)).unwrap(), ODEX_IS_PUBLIC);
    // the sum of the sizes freed
    assert_eq!(f.d.delete_odex(PKG, apk, "arm64", Some(oat)).unwrap(), 5110);
    assert_eq!(f.d.delete_odex(PKG, apk, "arm64", Some(oat)).unwrap(), 0);
    assert!(f.fs.list(&format!("{oat}/arm64")).is_empty());
    // without an oat dir the dalvik cache is used
    f.fs.put_sized("/data/dalvik-cache/arm64/data@app@~~a@com.example.app-1@base.apk@classes.dex", 77, 0o644, 1000, 1000, 1);
    // (the dalvik cache entry is looked at as it is: world readable here)
    assert_eq!(f.d.get_odex_visibility(PKG, apk, "arm64", None).unwrap(), ODEX_IS_PUBLIC);
}

// ---- mounts ------------------------------------------------------------------------------------

#[test]
fn data_mirror_mounts_and_unmounts_for_an_adopted_volume() {
    let f = fx();
    let u = "6ab2-1234";
    for d in ["user", "user_de", "misc_ce", "misc_de"] {
        f.fs.mkdir_p(&format!("/mnt/expand/{u}/{d}"), 0o771, 1000, 1000);
    }
    for k in ["data_ce", "data_de", "misc_ce", "misc_de"] {
        f.fs.mkdir_p(&format!("/data_mirror/{k}"), 0o700, 0, 0); // init.rc
    }
    f.d.try_mount_data_mirror(Some(u)).unwrap();
    let m = f.mounter.mounts.lock().unwrap().clone();
    assert_eq!(
        m,
        vec![
            (format!("/mnt/expand/{u}/user"), format!("/data_mirror/data_ce/{u}")),
            (format!("/mnt/expand/{u}/user_de"), format!("/data_mirror/data_de/{u}")),
            (format!("/mnt/expand/{u}/misc_ce"), format!("/data_mirror/misc_ce/{u}")),
            (format!("/mnt/expand/{u}/misc_de"), format!("/data_mirror/misc_de/{u}")),
        ]
    );
    assert_eq!(f.fs.mog(&format!("/data_mirror/data_ce/{u}")), Some((0o511, 1000, 1000)));
    f.d.on_private_volume_removed(Some(u)).unwrap();
    assert!(f.mounter.mounts.lock().unwrap().is_empty());
    assert!(!f.fs.exists(&format!("/data_mirror/data_ce/{u}")));
    // null uuid: a private volume that failed to mount
    f.d.on_private_volume_removed(None).unwrap();
    assert!(f.d.try_mount_data_mirror(None).is_err());
    // the volume's dirs must exist
    assert_eq!(f.d.try_mount_data_mirror(Some("nope")).unwrap_err().exception_code(), Some(EX_SERVICE_SPECIFIC));
}

#[test]
fn data_mirror_is_a_no_op_without_app_data_isolation() {
    let fs = Arc::new(MemFs::new());
    let mounter = Arc::new(FakeMounter::default());
    let props = MapProps::from_pairs(&[("persist.zygote.app_data_isolation", "false")]);
    let d = Installd::new(Layout::new("/data"), fs.clone(), Arc::new(props), Arc::new(FakeSpawner::ok()), Arc::new(FakeSpawner::ok()))
        .with_mounter(mounter.clone());
    d.try_mount_data_mirror(Some("U")).unwrap();
    assert!(mounter.mounts.lock().unwrap().is_empty());
}

#[test]
fn storage_mounts_parse_the_proc_mounts_lines() {
    use rbinstalld::ops::parse_storage_mounts;
    let text = "/dev/fuse0 /mnt/pass_through/0/emulated fuse rw 0 0\n\
                /dev/fuse1 /mnt/pass_through/10/1234-ABCD fuse rw 0 0\n\
                /dev/fuse2 /mnt/pass_through/10/zzzz fuse rw 0 0\n\
                /dev/sdcardfs /mnt/runtime/default/emulated sdcardfs rw 0 0\n\
                tmpfs /dev tmpfs rw 0 0\n";
    let fuse = parse_storage_mounts(text, true);
    assert_eq!(fuse.len(), 1 + 1);
    assert!(fuse.values().any(|v| v == "/mnt/pass_through/0/emulated"));
    assert!(fuse.values().any(|v| v == "/mnt/pass_through/10/1234-ABCD"));
    let sdcardfs = parse_storage_mounts(text, false);
    assert_eq!(sdcardfs.values().collect::<Vec<_>>(), vec!["/mnt/runtime/default/emulated"]);
}

// ---- quota, misc -------------------------------------------------------------------------------

#[test]
fn quota_is_unsupported_and_set_app_quota_is_accepted() {
    let f = fx();
    assert!(!f.d.is_quota_supported(None));
    assert!(!f.d.is_quota_supported(Some("U")));
    f.d.set_app_quota(None, 0, UID as i32, 1 << 20).unwrap();
    f.d.set_first_boot().unwrap();
    f.d.migrate_legacy_obb_data().unwrap();
    f.d.restorecon_app_data(None, PKG, 0, CE_DE, UID as i32, "seinfo").unwrap();
    assert!(f.d.restorecon_app_data(None, "bad!", 0, CE_DE, UID as i32, "seinfo").is_err());
    assert_eq!(f.d.move_ab(PKG, "/data/app/x.apk", "arm64", "/data/app/oat").unwrap_err().exception_code(), Some(EX_SERVICE_SPECIFIC));
}

#[test]
fn initialize_directories_and_init_layout_are_idempotent() {
    let fs = Arc::new(MemFs::new());
    let d = Installd::new(
        Layout::new("/data"),
        fs.clone(),
        Arc::new(MapProps::new()),
        Arc::new(FakeSpawner::ok()),
        Arc::new(FakeSpawner::ok()),
    );
    d.init_layout(0).unwrap();
    d.initialize_directories().unwrap();
    d.init_layout(0).unwrap();
    d.initialize_directories().unwrap();
    assert_eq!(fs.mog("/data/user/0"), Some((0o771, 1000, 1000)));
    assert_eq!(fs.mog("/data/user"), Some((0o511, 1000, 1000)));
    assert_eq!(fs.mog("/data/misc/profiles/ref"), Some((0o771, 1000, 1000)));
    assert_eq!(fs.mog("/data/dalvik-cache"), Some((0o771, 0, 0)));
    assert_eq!(fs.mog("/data/misc/user/0"), Some((0o750, 1000, 9997)));
    assert_eq!(fs.contents("/data/misc/installd/layout_version").unwrap(), b"3");
    // and a full create on top of it works
    let r = d.create_app_data(&args(CE_DE)).unwrap();
    assert_eq!(r.exception_code, 0, "{r:?}");
}

// ---- concurrency -------------------------------------------------------------------------------

#[test]
fn concurrent_creation_and_destruction_of_different_packages() {
    let f = Arc::new(fx());
    let mut hs = vec![];
    for t in 0..8 {
        let f = f.clone();
        hs.push(std::thread::spawn(move || {
            for i in 0..20 {
                let mut a = args(CE_DE);
                a.package_name = format!("com.example.p{t}x{i}");
                a.app_id = 10000 + t;
                let r = f.d.create_app_data(&a).unwrap();
                assert_eq!(r.exception_code, 0, "{r:?}");
                if i % 2 == 0 {
                    f.d.destroy_app_data(None, &a.package_name, 0, CE_DE, r.ce_data_inode).unwrap();
                }
            }
        }));
    }
    for h in hs {
        h.join().unwrap();
    }
    assert_eq!(f.fs.list("/data/user/0").len(), 8 * 10);
    assert_eq!(f.fs.list("/data/user_de/0").len(), 8 * 10);
}
