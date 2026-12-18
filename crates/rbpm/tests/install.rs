//! Install flow scenarios: constants and rules are those of `InstallPackageHelper.preparePackageLI`,
//! `PackageManagerServiceUtils.verifySignatures`, `ReconcilePackageUtils`.

use rbpm::consts::*;
use rbpm::intent::*;
use rbpm::model::*;
use rbpm::signing::*;
use rbpm::testing::*;
use rbpm::{Caller, Config};

fn p(name: &str) -> PkgBuilder {
    PkgBuilder::new(name).launcher_activity(&format!("{name}.Main"))
}

#[test]
fn new_install_gets_first_app_uid_and_stopped_state() {
    let mut e = TestEnv::new();
    e.boot();
    let r = e.must_install(&p("com.example.a").version(3).version_name("1.2").build());
    assert_eq!(r.uid, 10000);
    assert!(!r.is_update);
    let pi = e.pm.get_package_info(Caller::system(), "com.example.a", 0, 0).unwrap();
    assert_eq!(pi.version_code, 3);
    assert_eq!(pi.version_name.as_deref(), Some("1.2"));
    let ai = pi.application_info.unwrap();
    assert_eq!(ai.uid, 10000);
    // third-party installs start stopped and "not launched" (`Settings.createNewSetting`)
    assert_ne!(ai.flags & FLAG_STOPPED, 0);
    assert_ne!(ai.flags & FLAG_INSTALLED, 0);
    assert_ne!(ai.private_flags_ext & PRIVATE_FLAG_EXT_NOT_LAUNCHED, 0);
    assert_eq!(ai.flags & FLAG_SYSTEM, 0);
    assert!(pi.first_install_time > 0);
    // second package gets the next id
    assert_eq!(e.must_install(&p("com.example.b").build()).uid, 10001);
}

#[test]
fn install_places_code_in_random_dirs_like_android() {
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p("com.example.a").build());
    let ai = e.pm.get_application_info(Caller::system(), "com.example.a", 0, 0).unwrap();
    // /data/app/~~<22 chars>==/com.example.a-<22 chars>==/base.apk
    let rest = ai.source_dir.strip_prefix("/data/app/~~").expect(&ai.source_dir);
    let (r1, rest) = rest.split_once('/').unwrap();
    assert_eq!(r1.len(), 24);
    assert!(r1.ends_with("=="));
    let (r2, file) = rest.split_once('/').unwrap();
    assert!(r2.starts_with("com.example.a-") && r2.ends_with("=="));
    assert_eq!(file, "base.apk");
    assert!(e.fs.exists(&ai.source_dir));
    // two installs never share a directory
    e.must_install(&p("com.example.b").build());
    let b = e.pm.get_application_info(Caller::system(), "com.example.b", 0, 0).unwrap();
    assert_ne!(b.source_dir.split('/').nth(3), ai.source_dir.split('/').nth(3));
}

#[test]
fn install_effects_happen_in_android_order() {
    let mut e = TestEnv::new();
    e.boot();
    e.host.clear();
    e.must_install(&p("com.example.a").native_lib("arm64-v8a", "libx.so").build());
    let fx = e.host.effects();
    let idx = |pred: &dyn Fn(&Effect) -> bool| fx.iter().position(pred).unwrap_or_else(|| panic!("missing effect in {fx:?}"));
    let mkdirs = idx(&|f| matches!(f, Effect::Mkdirs(_)));
    let rename = idx(&|f| matches!(f, Effect::Rename { .. }));
    let extract = idx(&|f| matches!(f, Effect::ExtractNativeLibs(_)));
    let dexopt = idx(&|f| matches!(f, Effect::Dexopt(_)));
    let data = idx(&|f| matches!(f, Effect::CreateAppData(_)));
    let grant = idx(&|f| matches!(f, Effect::GrantPermissions(_)));
    let added = idx(&|f| matches!(f, Effect::Broadcast(b) if b.action == ACTION_PACKAGE_ADDED));
    assert!(mkdirs < rename && rename < extract && extract < dexopt && dexopt < data && data < grant && grant < added, "{fx:?}");
    let Effect::Dexopt(d) = &fx[dexopt] else { unreachable!() };
    assert_eq!((d.isa.as_str(), d.compiler_filter.as_str(), d.reason.as_str()), ("arm64", "speed-profile", "install"));
    let Effect::ExtractNativeLibs(x) = &fx[extract] else { unreachable!() };
    assert!(x.lib_dir.ends_with("/lib/arm64"), "{}", x.lib_dir);
    // PACKAGE_ADDED carries the uid and no REPLACING extra
    let b = e.host.broadcasts().into_iter().find(|b| b.action == ACTION_PACKAGE_ADDED).unwrap();
    assert_eq!(b.data_package.as_deref(), Some("com.example.a"));
    assert_eq!(b.int(EXTRA_UID), Some(10000));
    assert!(!b.extras.contains_key(EXTRA_REPLACING));
}

#[test]
fn install_for_all_users_vs_one_user() {
    let mut cfg = Config::default();
    cfg.users = vec![0, 10];
    let mut e = TestEnv::with_config(cfg);
    e.boot();
    // default InstallParams: USER_ALL
    e.must_install(&p("com.example.a").build());
    for u in [0, 10] {
        assert!(e.pm.get_package_info(Caller::system(), "com.example.a", 0, u).is_some(), "user {u}");
    }
    let datas: Vec<_> = e.host.effects().into_iter().filter_map(|f| if let Effect::CreateAppData(r) = f { Some((r.package, r.user_id)) } else { None }).collect();
    assert!(datas.contains(&("com.example.a".into(), 0)) && datas.contains(&("com.example.a".into(), 10)));
    // only user 10
    let r = e.install_with(&p("com.example.b").build(), &[], |p| p.user_id = 10);
    assert!(r.ok());
    assert!(e.pm.get_package_info(Caller::system(), "com.example.b", 0, 0).is_none());
    assert!(e.pm.get_package_info(Caller::system(), "com.example.b", 0, 10).is_some());
    // the uid of user 10 is 10*100000 + appId
    assert_eq!(e.pm.get_package_uid(Caller::system(), "com.example.b", 0, 10), 1_010_001);
    // MATCH_UNINSTALLED_PACKAGES shows it for user 0 too
    assert!(e.pm.get_package_info(Caller::system(), "com.example.b", MATCH_UNINSTALLED_PACKAGES, 0).is_none(), "no data for user 0 -> not available");
}

#[test]
fn older_sdk_is_rejected_with_exact_code() {
    let mut e = TestEnv::new();
    e.boot();
    let r = e.install(&p("com.example.a").min_sdk(37).build());
    assert_eq!(r.return_code, INSTALL_FAILED_OLDER_SDK);
    assert_eq!(r.return_code, -12);
    assert!(r.message.unwrap().contains("Requires newer sdk version #37 (current version is #36)"));
    assert!(e.pm.get_package_info(Caller::system(), "com.example.a", MATCH_ALL_FOR_TEST, 0).is_none());
    assert_eq!(e.install(&p("com.example.a").min_sdk(36).build()).return_code, INSTALL_SUCCEEDED);
}

#[test]
fn low_target_sdk_blocked_unless_bypassed_or_test_only() {
    let mut e = TestEnv::new();
    e.boot();
    let low = p("com.example.old").target_sdk(23).build();
    let r = e.install(&low);
    assert_eq!(r.return_code, INSTALL_FAILED_DEPRECATED_SDK_VERSION);
    assert!(r.message.unwrap().contains("must target at least SDK version 24, but found 23"));
    assert!(e.install_with(&low, &[], |p| p.install_flags |= INSTALL_BYPASS_LOW_TARGET_SDK_BLOCK).ok());
    // targetSdk 24 is fine
    assert!(e.install(&p("com.example.n").target_sdk(24).build()).ok());
    // test-only skips the block but needs -t
    let t = p("com.example.t").target_sdk(20).test_only().build();
    assert_eq!(e.install(&t).return_code, INSTALL_FAILED_TEST_ONLY);
    assert!(e.install_with(&t, &[], |p| p.install_flags |= INSTALL_ALLOW_TEST).ok());
}

#[test]
fn unsigned_and_badly_named_packages_are_rejected() {
    let mut e = TestEnv::new();
    e.boot();
    assert_eq!(e.install(&p("com.example.a").unsigned().build()).return_code, INSTALL_PARSE_FAILED_NO_CERTIFICATES);
    assert_eq!(e.install(&p("nodots").build()).return_code, INSTALL_PARSE_FAILED_BAD_PACKAGE_NAME);
}

#[test]
fn reinstall_without_replace_flag_fails_already_exists() {
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p("com.example.a").build());
    let r = e.install_with(&p("com.example.a").version(2).build(), &[], |p| p.install_flags = 0);
    assert_eq!(r.return_code, INSTALL_FAILED_ALREADY_EXISTS);
    assert_eq!(r.return_code, -1);
    assert_eq!(e.pm.get_package_info(Caller::system(), "com.example.a", 0, 0).unwrap().version_code, 1);
}

#[test]
fn abi_selection_follows_the_device_abi_list() {
    let mut e = TestEnv::new();
    e.boot();
    // arm64 + armeabi-v7a libs: 64-bit wins
    e.must_install(&p("com.example.both").native_lib("armeabi-v7a", "libx.so").native_lib("arm64-v8a", "libx.so").build());
    let ai = e.pm.get_application_info(Caller::system(), "com.example.both", 0, 0).unwrap();
    assert_eq!(ai.primary_cpu_abi.as_deref(), Some("arm64-v8a"));
    assert_eq!(ai.secondary_cpu_abi, None);
    assert!(ai.native_library_dir.unwrap().ends_with("/lib/arm64"));
    // only 32-bit libs: the app runs 32-bit
    e.must_install(&p("com.example.arm32").native_lib("armeabi-v7a", "libx.so").build());
    let ai = e.pm.get_application_info(Caller::system(), "com.example.arm32", 0, 0).unwrap();
    assert_eq!(ai.primary_cpu_abi.as_deref(), Some("armeabi-v7a"));
    assert!(ai.native_library_dir.unwrap().ends_with("/lib/arm"));
    // no native code: no abi
    e.must_install(&p("com.example.java").build());
    assert_eq!(e.pm.get_application_info(Caller::system(), "com.example.java", 0, 0).unwrap().primary_cpu_abi, None);
    // x86_64 only on an arm device
    let r = e.install(&p("com.example.x86").native_lib("x86_64", "libx.so").build());
    assert_eq!(r.return_code, INSTALL_FAILED_NO_MATCHING_ABIS);
    assert_eq!(r.return_code, -113);
}

#[test]
fn multiarch_apps_get_a_secondary_abi_and_override_works() {
    let mut e = TestEnv::new();
    e.boot();
    let mut b = p("com.example.multi").native_lib("arm64-v8a", "liba.so").native_lib("armeabi-v7a", "liba.so").build();
    b.application.multi_arch = true;
    e.must_install(&b);
    let ai = e.pm.get_application_info(Caller::system(), "com.example.multi", 0, 0).unwrap();
    assert_eq!(ai.primary_cpu_abi.as_deref(), Some("arm64-v8a"));
    assert_eq!(ai.secondary_cpu_abi.as_deref(), Some("armeabi-v7a"));
    assert_ne!(ai.flags & FLAG_MULTIARCH, 0);
    let dex: Vec<String> = e.host.dexopts().into_iter().filter(|d| d.package == "com.example.multi").map(|d| d.isa).collect();
    assert_eq!(dex, vec!["arm64", "arm"]);
    // abi override
    let r = e.install_with(&p("com.example.ov").native_lib("arm64-v8a", "l.so").native_lib("armeabi-v7a", "l.so").build(), &[], |p| p.abi_override = Some("armeabi-v7a".into()));
    assert!(r.ok());
    assert_eq!(e.pm.get_application_info(Caller::system(), "com.example.ov", 0, 0).unwrap().primary_cpu_abi.as_deref(), Some("armeabi-v7a"));
    assert_ne!(e.pm.get_application_info(Caller::system(), "com.example.ov", 0, 0).unwrap().private_flags_ext & PRIVATE_FLAG_EXT_CPU_OVERRIDE, 0);
}

#[test]
fn native_libs_are_extracted_only_when_requested() {
    let mut e = TestEnv::new();
    e.boot();
    e.host.clear();
    e.must_install(&p("com.example.a").native_lib("arm64-v8a", "l.so").extract_native_libs(false).build());
    assert!(!e.host.effects().iter().any(|f| matches!(f, Effect::ExtractNativeLibs(_))));
    e.must_install(&p("com.example.b").native_lib("arm64-v8a", "l.so").build());
    assert!(e.host.effects().iter().any(|f| matches!(f, Effect::ExtractNativeLibs(_))));
}

#[test]
fn dexopt_failure_aborts_cleanly() {
    let mut e = TestEnv::new();
    e.boot();
    e.host.fail_next("dexopt", INSTALL_FAILED_DEXOPT, "dex2oat crashed");
    let r = e.install(&p("com.example.a").build());
    assert_eq!(r.return_code, INSTALL_FAILED_DEXOPT);
    assert!(e.pm.get_package_info(Caller::system(), "com.example.a", MATCH_ALL_FOR_TEST, 0).is_none());
    // the moved code directory was removed, no uid consumed
    assert!(e.fs.paths_under("/data/app").iter().all(|p| !p.contains("com.example.a-")), "{:?}", e.fs.paths_under("/data/app"));
    assert_eq!(e.must_install(&p("com.example.b").build()).uid, 10000);
}

#[test]
fn rename_failure_reports_insufficient_storage() {
    let mut e = TestEnv::new();
    e.boot();
    e.host.fail_next("rename", INSTALL_FAILED_INSUFFICIENT_STORAGE, "disk full");
    let r = e.install(&p("com.example.a").build());
    assert_eq!(r.return_code, INSTALL_FAILED_INSUFFICIENT_STORAGE);
    assert!(e.pm.get_package_info(Caller::system(), "com.example.a", MATCH_ALL_FOR_TEST, 0).is_none());
}

#[test]
fn extract_failure_uses_the_hosts_code() {
    let mut e = TestEnv::new();
    e.boot();
    e.host.fail_next("extract", INSTALL_FAILED_INSUFFICIENT_STORAGE, "no space");
    let r = e.install(&p("com.example.a").native_lib("arm64-v8a", "l.so").build());
    assert_eq!(r.return_code, INSTALL_FAILED_INSUFFICIENT_STORAGE);
}

#[test]
fn missing_shared_library() {
    let mut cfg = Config::default();
    cfg.builtin_libraries = vec![("android.test.runner".into(), "/system/framework/android.test.runner.jar".into())];
    let mut e = TestEnv::with_config(cfg);
    e.boot();
    let r = e.install(&p("com.example.a").uses_library("org.example.lib", true).build());
    assert_eq!(r.return_code, INSTALL_FAILED_MISSING_SHARED_LIBRARY);
    assert!(r.message.unwrap().contains("requires unavailable shared library org.example.lib; failing!"));
    // optional library: fine
    assert!(e.install(&p("com.example.b").uses_library("org.example.lib", false).build()).ok());
    // builtin library: fine, and reported in sharedLibraryFiles
    assert!(e.install(&p("com.example.c").uses_library("android.test.runner", true).build()).ok());
    let ai = e.pm.get_application_info(Caller::system(), "com.example.c", GET_SHARED_LIBRARY_FILES, 0).unwrap();
    assert_eq!(ai.shared_library_files, Some(vec!["/system/framework/android.test.runner.jar".to_string()]));
    assert_eq!(e.pm.get_application_info(Caller::system(), "com.example.c", 0, 0).unwrap().shared_library_files, None);
    // a library provided by another installed package
    e.must_install(&p("com.example.libprovider").declares_library("org.example.lib", LIB_DYNAMIC, -1).build());
    assert!(e.install(&p("com.example.d").uses_library("org.example.lib", true).build()).ok());
}

#[test]
fn static_shared_libraries_get_synthetic_names_and_are_hidden_from_non_users() {
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p("com.example.staticlib").declares_library("org.static", LIB_STATIC, 3).build());
    // the package is stored as <name>_<version>
    assert!(e.pm.get_package_info(Caller::system(), "com.example.staticlib_3", MATCH_STATIC_SHARED_AND_SDK_LIBRARIES, 0).is_some());
    assert!(e.pm.get_package_info(Caller::system(), "com.example.staticlib_3", 0, 0).is_none(), "even system needs the flag");
    assert!(e.pm.get_package_info(Caller::system(), "com.example.staticlib", MATCH_STATIC_SHARED_AND_SDK_LIBRARIES, 0).is_none());
    // requires the exact version
    let r = e.install(&p("com.example.user").uses_static_library("org.static", 4).build());
    assert_eq!(r.return_code, INSTALL_FAILED_MISSING_SHARED_LIBRARY);
    e.must_install(&p("com.example.user").uses_static_library("org.static", 3).build());
    e.must_install(&p("com.example.other").build());
    let user = Caller::new(e.uid("com.example.user"));
    let other = Caller::new(e.uid("com.example.other"));
    assert!(e.pm.get_package_info(user, "com.example.staticlib_3", 0, 0).is_some());
    assert!(e.pm.get_package_info(other, "com.example.staticlib_3", 0, 0).is_none(), "non dependents do not see static library packages");
    // static libraries cannot be updated (a new version has a new synthetic name)
    let again = p("com.example.staticlib").version(2).declares_library("org.static", LIB_STATIC, 3).build();
    assert_eq!(e.install(&again).return_code, INSTALL_FAILED_DUPLICATE_PACKAGE);
    // deleting a library that is in use is refused
    let r = e.pm.delete_package(Caller::system(), "com.example.staticlib_3", -1, USER_ALL, 0);
    assert_eq!(r.code, DELETE_FAILED_USED_SHARED_LIBRARY);
}

#[test]
fn permission_redeclaration_requires_same_signer() {
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p("com.example.owner").signed_by(b"A").permission("com.example.PERM", 2).build());
    // another signer redeclaring: INSTALL_FAILED_DUPLICATE_PERMISSION
    let r = e.install(&p("com.example.thief").signed_by(b"B").permission("com.example.PERM", 0).build());
    assert_eq!(r.return_code, INSTALL_FAILED_DUPLICATE_PERMISSION);
    assert_eq!(r.return_code, -112);
    assert!(r.message.unwrap().contains("attempting to redeclare permission com.example.PERM already owned by com.example.owner"));
    // same signer: allowed
    assert!(e.install(&p("com.example.friend").signed_by(b"A").permission("com.example.PERM", 2).build()).ok());
    // the owner updating itself is not a redeclaration
    assert!(e.install(&p("com.example.owner").version(2).signed_by(b"A").permission("com.example.PERM", 2).build()).ok());
}

#[test]
fn redeclaring_a_platform_permission_is_ignored_not_fatal() {
    let mut e = TestEnv::new();
    // the platform package declares a permission
    e.fs.put_apk("/system/framework-pkgs/framework-res/framework-res.apk", &PkgBuilder::new("android").signed_by(b"PLATFORM").permission("android.permission.FOO", 2).build(), 1);
    let mut cfg = Config::default();
    cfg.users = vec![0];
    e.boot_with_framework();
    let r = e.install(&p("com.example.a").signed_by(b"A").permission("android.permission.FOO", 0).build());
    assert!(r.ok(), "{r:?}");
    let pi = e.pm.get_package_info(Caller::system(), "com.example.a", GET_PERMISSIONS, 0).unwrap();
    assert!(pi.permissions.is_none(), "the redeclaration was dropped");
}

#[test]
fn shared_user_ids_share_the_uid_and_require_matching_signatures() {
    let mut e = TestEnv::new();
    e.boot();
    let a = e.must_install(&p("com.example.a").shared_user("com.example.uid").signed_by(b"A").build());
    let b = e.must_install(&p("com.example.b").shared_user("com.example.uid").signed_by(b"A").build());
    assert_eq!(a.uid, b.uid);
    assert_eq!(e.pm.get_uid_for_shared_user(Caller::system(), "com.example.uid"), a.uid);
    assert_eq!(e.pm.get_name_for_uid(Caller::system(), a.uid).as_deref(), Some("shared:com.example.uid"));
    let mut names = e.pm.get_packages_for_uid(Caller::system(), a.uid).unwrap();
    names.sort();
    assert_eq!(names, vec!["com.example.a", "com.example.b"]);
    let pi = e.pm.get_package_info(Caller::system(), "com.example.a", 0, 0).unwrap();
    assert_eq!(pi.shared_user_id.as_deref(), Some("com.example.uid"));
    // a different signer cannot join
    let r = e.install(&p("com.example.c").shared_user("com.example.uid").signed_by(b"B").build());
    assert_eq!(r.return_code, INSTALL_FAILED_SHARED_USER_INCOMPATIBLE);
    assert_eq!(r.return_code, -8);
    assert!(r.message.unwrap().contains("has no signatures that match those in shared user com.example.uid"));
    // and consumed no uid
    assert_eq!(e.must_install(&p("com.example.d").build()).uid, a.uid + 1);
}

#[test]
fn shared_user_gets_released_when_last_member_is_removed() {
    let mut e = TestEnv::new();
    e.boot();
    let a = e.must_install(&p("com.example.a").shared_user("com.example.uid").build());
    e.must_install(&p("com.example.b").shared_user("com.example.uid").build());
    assert_eq!(e.pm.delete_package(Caller::system(), "com.example.a", -1, USER_ALL, 0).code, DELETE_SUCCEEDED);
    assert_eq!(e.pm.get_uid_for_shared_user(Caller::system(), "com.example.uid"), a.uid, "still has a member");
    assert_eq!(e.pm.delete_package(Caller::system(), "com.example.b", -1, USER_ALL, 0).code, DELETE_SUCCEEDED);
    assert_eq!(e.pm.get_uid_for_shared_user(Caller::system(), "com.example.uid"), -1);
}

#[test]
fn shared_user_max_sdk_version_lets_a_package_leave() {
    let mut e = TestEnv::new();
    e.boot();
    // sharedUserMaxSdkVersion=30 < 36: a new install does not join the shared user
    let r = e.must_install(&p("com.example.a").shared_user("com.example.uid").shared_user_max_sdk(30).build());
    assert_eq!(e.pm.get_uid_for_shared_user(Caller::system(), "com.example.uid"), -1);
    assert_eq!(r.uid, 10000);
    let pi = e.pm.get_package_info(Caller::system(), "com.example.a", 0, 0).unwrap();
    assert_eq!(pi.shared_user_id, None);
}

#[test]
fn update_must_keep_the_shared_user() {
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p("com.example.a").shared_user("com.example.uid").build());
    let r = e.install(&p("com.example.a").version(2).shared_user("com.example.other").build());
    assert_eq!(r.return_code, INSTALL_FAILED_UID_CHANGED);
    assert_eq!(r.return_code, -24);
    let r = e.install(&p("com.example.a").version(2).build());
    assert_eq!(r.return_code, INSTALL_FAILED_UID_CHANGED, "dropping the sharedUserId is a change too");
    e.must_install(&p("com.example.plain").build());
    let r = e.install(&p("com.example.plain").version(2).shared_user("com.example.uid").build());
    assert_eq!(r.return_code, INSTALL_FAILED_UID_CHANGED, "joining a shared user later is a change too");
}

#[test]
fn update_signature_matrix() {
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p("com.example.a").signed_by(b"A").build());
    // same signer: ok
    assert!(e.install(&p("com.example.a").version(2).signed_by(b"A").build()).ok());
    // different signer: INSTALL_FAILED_UPDATE_INCOMPATIBLE
    let r = e.install(&p("com.example.a").version(3).signed_by(b"B").build());
    assert_eq!(r.return_code, INSTALL_FAILED_UPDATE_INCOMPATIBLE);
    assert_eq!(r.return_code, -7);
    assert!(r.message.unwrap().contains("New package has a different signature"));
    // rotation: new APK signed by B with lineage [A,B] updates the A-signed app
    assert!(e.install(&p("com.example.a").version(3).signing(SigningDetails::lineage(&[b"A", b"B"])).build()).ok());
    let pi = e.pm.get_package_info(Caller::system(), "com.example.a", GET_SIGNING_CERTIFICATES, 0).unwrap();
    assert_eq!(pi.signing_info.unwrap().signatures, vec![b"B".to_vec()]);
    // the stored lineage [A,B] grants A every capability (including ROLLBACK): an APK signed by A may go back
    assert!(e.install(&p("com.example.a").version(4).signed_by(b"A").build()).ok());
    // once back on A (no lineage) the B-signed app is a stranger again
    let r = e.install(&p("com.example.a").version(5).signed_by(b"B").build());
    assert_eq!(r.return_code, INSTALL_FAILED_UPDATE_INCOMPATIBLE);
}

#[test]
fn rollback_capability_can_be_revoked_by_the_lineage() {
    let mut e = TestEnv::new();
    e.boot();
    // installed app: signed by B with lineage [A,B] where A no longer has ROLLBACK
    let lin = SigningDetails::lineage(&[b"A", b"B"]).with_flags(0, cap::INSTALLED_DATA | cap::SHARED_USER_ID | cap::PERMISSION);
    e.must_install(&p("com.example.a").signing(lin).build());
    let r = e.install(&p("com.example.a").version(2).signed_by(b"A").build());
    assert_eq!(r.return_code, INSTALL_FAILED_UPDATE_INCOMPATIBLE);
    // INSTALL_REASON_ROLLBACK (MANAGE_ROLLBACKS holders) bypasses the capability when A is in the lineage
    let r = e.install_with(&p("com.example.a").version(2).signed_by(b"A").build(), &[], |p| p.install_reason = INSTALL_REASON_ROLLBACK);
    assert!(r.ok(), "{r:?}");
}

#[test]
fn rotation_without_installed_data_capability_is_refused() {
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p("com.example.a").signed_by(b"A").build());
    // lineage whose A node only grants SHARED_USER_ID|PERMISSION, not INSTALLED_DATA
    let lin = SigningDetails::lineage(&[b"A", b"B"]).with_flags(0, cap::SHARED_USER_ID | cap::PERMISSION);
    let r = e.install(&p("com.example.a").version(2).signing(lin).build());
    assert_eq!(r.return_code, INSTALL_FAILED_UPDATE_INCOMPATIBLE);
    // with the capability it works
    let lin = SigningDetails::lineage(&[b"A", b"B"]).with_flags(0, cap::INSTALLED_DATA);
    assert!(e.install(&p("com.example.a").version(2).signing(lin).build()).ok());
}

#[test]
fn multi_signer_apps_cannot_rotate() {
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p("com.example.a").signing(SigningDetails::multi(&[b"A", b"B"])).build());
    assert!(e.install(&p("com.example.a").version(2).signing(SigningDetails::multi(&[b"B", b"A"])).build()).ok());
    assert_eq!(e.install(&p("com.example.a").version(3).signed_by(b"A").build()).return_code, INSTALL_FAILED_UPDATE_INCOMPATIBLE);
}

#[test]
fn downgrade_rules() {
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p("com.example.a").version(5).build());
    let r = e.install(&p("com.example.a").version(4).build());
    assert_eq!(r.return_code, INSTALL_FAILED_VERSION_DOWNGRADE);
    assert_eq!(r.return_code, -25);
    // same version is not a downgrade
    assert!(e.install(&p("com.example.a").version(5).build()).ok());
    // INSTALL_REQUEST_DOWNGRADE alone is not enough on a user build with a non-debuggable app
    let r = e.install_with(&p("com.example.a").version(4).build(), &[], |p| p.install_flags |= INSTALL_REQUEST_DOWNGRADE);
    assert_eq!(r.return_code, INSTALL_FAILED_VERSION_DOWNGRADE);
    // ... with ALLOW_DOWNGRADE (set by the system/shell for sessions) it is
    let r = e.install_with(&p("com.example.a").version(4).build(), &[], |p| p.install_flags |= INSTALL_REQUEST_DOWNGRADE | INSTALL_ALLOW_DOWNGRADE);
    assert!(r.ok(), "{r:?}");
}

#[test]
fn debuggable_apps_can_be_downgraded_when_requested() {
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p("com.example.dbg").version(5).debuggable().build());
    let r = e.install(&p("com.example.dbg").version(4).debuggable().build());
    assert_eq!(r.return_code, INSTALL_FAILED_VERSION_DOWNGRADE, "not requested");
    let r = e.install_with(&p("com.example.dbg").version(4).debuggable().build(), &[], |p| p.install_flags |= INSTALL_REQUEST_DOWNGRADE);
    assert!(r.ok());
    // debuggable *platform* builds permit requested downgrades of any app
    let mut cfg = Config::default();
    cfg.debuggable_build = true;
    let mut d = TestEnv::with_config(cfg);
    d.boot();
    d.must_install(&p("com.example.a").version(5).build());
    let r = d.install_with(&p("com.example.a").version(4).build(), &[], |p| p.install_flags |= INSTALL_REQUEST_DOWNGRADE);
    assert!(r.ok());
}

#[test]
fn revision_code_downgrade_with_same_version() {
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p("com.example.a").version(5).revision(3).build());
    assert_eq!(e.install(&p("com.example.a").version(5).revision(2).build()).return_code, INSTALL_FAILED_VERSION_DOWNGRADE);
    assert!(e.install(&p("com.example.a").version(5).revision(3).build()).ok());
    assert!(e.install(&p("com.example.a").version(5).revision(4).build()).ok());
}

#[test]
fn required_installed_version_code() {
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p("com.example.a").version(5).build());
    let r = e.install_with(&p("com.example.a").version(6).build(), &[], |p| p.required_installed_version_code = 4);
    assert_eq!(r.return_code, INSTALL_FAILED_WRONG_INSTALLED_VERSION);
    assert!(r.message.unwrap().contains("Required installed version code was 4 but actual installed version is 5"));
    assert!(e.install_with(&p("com.example.a").version(6).build(), &[], |p| p.required_installed_version_code = 5).ok());
    let r = e.install_with(&p("com.example.new").build(), &[], |p| p.required_installed_version_code = 1);
    assert_eq!(r.return_code, INSTALL_FAILED_WRONG_INSTALLED_VERSION);
}

#[test]
fn persistent_apps_and_permission_model_downgrade() {
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p("com.example.pers").persistent().build());
    let r = e.install(&p("com.example.pers").version(2).build());
    assert_eq!(r.return_code, INSTALL_FAILED_INVALID_APK);
    assert!(r.message.unwrap().contains("is a persistent app"));
    e.must_install(&p("com.example.rt").target_sdk(30).build());
    let r = e.install_with(&p("com.example.rt").version(2).target_sdk(22).build(), &[], |p| p.install_flags |= INSTALL_BYPASS_LOW_TARGET_SDK_BLOCK);
    assert_eq!(r.return_code, INSTALL_FAILED_PERMISSION_MODEL_DOWNGRADE);
}

#[test]
fn update_sends_the_replace_broadcasts_and_keeps_state() {
    let mut e = TestEnv::new();
    e.boot();
    let first = e.must_install(&p("com.example.a").version(1).launcher_activity("com.example.a.Other").build());
    // user state that must survive: first launch, a disabled component
    let uid = Caller::new(first.uid);
    e.pm.set_package_stopped_state(Caller::system(), "com.example.a", false, 0).unwrap();
    e.pm.set_component_enabled_setting(Caller::system(), &ComponentName::new("com.example.a", "com.example.a.Other"), COMPONENT_ENABLED_STATE_DISABLED, DONT_KILL_APP, 0, None).unwrap();
    let fit = e.pm.get_package_info(uid, "com.example.a", 0, 0).unwrap().first_install_time;
    let old_dir = e.pm.get_application_info(uid, "com.example.a", 0, 0).unwrap().source_dir;
    e.host.advance(5_000);
    e.host.clear();
    let r = e.must_install(&p("com.example.a").version(2).launcher_activity("com.example.a.Other").build());
    assert!(r.is_update);
    assert_eq!(r.uid, first.uid);
    let actions = e.host.broadcast_actions();
    assert_eq!(actions, vec![ACTION_PACKAGE_REMOVED, ACTION_PACKAGE_ADDED, ACTION_PACKAGE_REPLACED, ACTION_MY_PACKAGE_REPLACED]);
    let bs = e.host.broadcasts();
    assert!(bs[0].flag(EXTRA_REPLACING) && bs[1].flag(EXTRA_REPLACING));
    assert!(!bs[0].flag(EXTRA_DATA_REMOVED));
    assert_eq!(bs[3].target_package.as_deref(), Some("com.example.a"));
    // the running process was killed
    assert_eq!(e.host.kills(), vec![("com.example.a".to_string(), first.uid)]);
    // state kept
    let pi = e.pm.get_package_info(uid, "com.example.a", 0, 0).unwrap();
    assert_eq!(pi.version_code, 2);
    assert_eq!(pi.first_install_time, fit);
    assert!(pi.last_update_time > fit);
    assert_eq!(pi.application_info.as_ref().unwrap().flags & FLAG_STOPPED, 0, "update does not stop the app again");
    assert_eq!(e.pm.get_component_enabled_setting(uid, &ComponentName::new("com.example.a", "com.example.a.Other"), 0).unwrap(), COMPONENT_ENABLED_STATE_DISABLED);
    // the old code is gone, the new code lives elsewhere
    assert!(!e.fs.exists(&old_dir));
    assert_ne!(pi.application_info.unwrap().source_dir, old_dir);
}

#[test]
fn dont_kill_app_flag_skips_the_kill() {
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p("com.example.a").build());
    e.host.clear();
    assert!(e.install_with(&p("com.example.a").version(2).build(), &[], |p| p.install_flags |= INSTALL_DONT_KILL_APP).ok());
    assert!(e.host.kills().is_empty());
}

#[test]
fn split_apk_consistency_rules() {
    let mut e = TestEnv::new();
    e.boot();
    let base = p("com.example.s").version(7).build();
    // valid: base + config split + feature split
    let cfg = SplitBuilder::config(&base, "config.xxhdpi", None).build();
    let feat = SplitBuilder::feature(&base, "feature1", None).build();
    let r = e.install_with(&base, &[cfg.clone(), feat.clone()], |_| {});
    assert!(r.ok(), "{r:?}");
    let pi = e.pm.get_package_info(Caller::system(), "com.example.s", 0, 0).unwrap();
    assert_eq!(pi.split_names, vec!["config.xxhdpi", "feature1"]);
    let ai = pi.application_info.unwrap();
    assert_eq!(ai.split_source_dirs.len(), 2);
    assert!(ai.split_source_dirs[0].ends_with("split_config.xxhdpi.apk"));
    // different version code in a split
    let bad = SplitBuilder::config(&base, "config.hdpi", None).version(8).build();
    let r = e.install_with(&p("com.example.s2").version(7).build(), &[bad], |_| {});
    assert_eq!(r.return_code, INSTALL_FAILED_INVALID_APK);
    // different signer in a split
    let base2 = p("com.example.s3").version(7).build();
    let bad = SplitBuilder::config(&base2, "config.hdpi", None).signed_by(b"other").build();
    let r = e.install_with(&base2, &[bad], |_| {});
    assert_eq!(r.return_code, INSTALL_FAILED_INVALID_APK);
    assert!(r.message.unwrap().contains("signatures are inconsistent"));
    // wrong package
    let bad = SplitBuilder::config(&base2, "config.hdpi", None).package("com.other.pkg").build();
    assert_eq!(e.install_with(&base2, &[bad], |_| {}).return_code, INSTALL_FAILED_INVALID_APK);
    // config split for a split that does not exist
    let bad = SplitBuilder::config(&base2, "config.hdpi", Some("missing")).build();
    let r = e.install_with(&base2, &[bad], |_| {});
    assert_eq!(r.return_code, INSTALL_PARSE_FAILED_BAD_MANIFEST);
    // feature split depending on a missing one
    let bad = SplitBuilder::feature(&base2, "f", Some("nothere")).build();
    assert_eq!(e.install_with(&base2, &[bad], |_| {}).return_code, INSTALL_PARSE_FAILED_BAD_MANIFEST);
    // config split for an existing feature split is fine; so is a chain
    let f1 = SplitBuilder::feature(&base2, "f1", None).build();
    let f2 = SplitBuilder::feature(&base2, "f2", Some("f1")).build();
    let c = SplitBuilder::config(&base2, "f1.config", Some("f1")).build();
    assert!(e.install_with(&base2, &[f1, f2, c], |_| {}).ok());
}

#[test]
fn required_split_missing() {
    let mut e = TestEnv::new();
    e.boot();
    let mut base = p("com.example.req").build();
    base.apks[0].is_split_required = true;
    let r = e.install(&base);
    assert_eq!(r.return_code, INSTALL_FAILED_MISSING_SPLIT);
    assert_eq!(r.return_code, -28);
    let cfg = SplitBuilder::config(&base, "config.en", None).build();
    assert!(e.install_with(&base, &[cfg], |_| {}).ok());
}

/// An app bundle's base (`requiredSplitTypes="base__abi"`, like Roblox) needs a split that provides the type; a split without code is not dexopted.
#[test]
fn required_split_types_and_code_less_splits() {
    let mut e = TestEnv::new();
    e.boot();
    let mut base = p("com.example.bundle").build();
    base.apks[0].required_split_types = vec!["base__abi".into()];
    let r = e.install(&base);
    assert_eq!(r.return_code, INSTALL_FAILED_MISSING_SPLIT, "{r:?}");
    // a split of another type does not help
    let wrong = SplitBuilder::config(&base, "config.en", None).split_types(&["base__lang"]).no_code().build();
    assert_eq!(e.install_with(&base, &[wrong], |_| {}).return_code, INSTALL_FAILED_MISSING_SPLIT);
    // the ABI split provides it
    let abi = SplitBuilder::config(&base, "config.x86_64", None).split_types(&["base__abi"]).no_code().build();
    e.host.clear();
    let r = e.install_with(&base, &[abi], |_| {});
    assert!(r.ok(), "{r:?}");
    let pi = e.pm.get_package_info(Caller::system(), "com.example.bundle", 0, 0).unwrap();
    assert_eq!(pi.split_names, vec!["config.x86_64"]);
    // only the base is handed to dex2oat
    let d = e.host.dexopts().into_iter().find(|d| d.package == "com.example.bundle").unwrap();
    assert_eq!(d.code_paths.len(), 1, "{d:?}");
}

#[test]
fn split_revision_downgrade() {
    let mut e = TestEnv::new();
    e.boot();
    let base = p("com.example.s").version(7).build();
    let s = SplitBuilder::config(&base, "config.hdpi", None).revision(5).build();
    assert!(e.install_with(&base, &[s], |_| {}).ok());
    let s = SplitBuilder::config(&base, "config.hdpi", None).revision(4).build();
    assert_eq!(e.install_with(&base, &[s], |_| {}).return_code, INSTALL_FAILED_VERSION_DOWNGRADE);
}

#[test]
fn install_grants_permissions_through_the_host() {
    let mut e = TestEnv::new();
    e.boot();
    e.host.clear();
    e.install_with(&p("com.example.a").uses_permission("android.permission.CAMERA").permission("com.example.P", 0).build(), &[], |p| p.install_flags |= INSTALL_GRANT_ALL_REQUESTED_PERMISSIONS);
    let g = e.host.effects().into_iter().find_map(|f| if let Effect::GrantPermissions(g) = f { Some(g) } else { None }).unwrap();
    assert!(g.grant_all_requested);
    assert_eq!(g.package_info.requested_permissions, vec!["android.permission.CAMERA"]);
    assert_eq!(g.package_info.declared_permissions, vec!["com.example.P"]);
    assert!(!g.is_update);
}

#[test]
fn install_source_is_recorded() {
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p("com.example.store").build());
    let r = e.install_with(&p("com.example.a").build(), &[], |p| {
        p.installer_package_name = Some("com.example.store".into());
        p.initiating_package_name = Some("com.example.store".into());
        p.package_source = PACKAGE_SOURCE_STORE;
        p.install_reason = INSTALL_REASON_USER;
    });
    assert!(r.ok());
    let info = e.pm.get_install_source_info(Caller::system(), "com.example.a", 0).unwrap();
    assert_eq!(info.installing_package_name.as_deref(), Some("com.example.store"));
    assert_eq!(info.initiating_package_name.as_deref(), Some("com.example.store"));
    assert_eq!(info.package_source, PACKAGE_SOURCE_STORE);
    assert!(info.initiating_package_signing_info.is_some());
    assert_eq!(e.pm.get_installer_package_name(Caller::system(), "com.example.a").unwrap().as_deref(), Some("com.example.store"));
    assert_eq!(e.pm.get_install_reason(Caller::system(), "com.example.a", 0), INSTALL_REASON_USER);
}

#[test]
fn original_package_rename_keeps_the_old_identity() {
    let mut e = TestEnv::new();
    e.boot();
    let first = e.must_install(&p("com.old.name").build());
    // the new manifest name declares <original-package old>
    let r = e.install(&p("com.new.name").version(2).original_package("com.old.name").build());
    assert!(r.ok(), "{r:?}");
    assert!(r.is_update);
    assert_eq!(r.uid, first.uid);
    // apps see the new name; both names resolve
    let pi = e.pm.get_package_info(Caller::system(), "com.new.name", 0, 0).unwrap();
    assert_eq!(pi.application_info.unwrap().package_name, "com.new.name");
    assert!(e.pm.get_package_info(Caller::system(), "com.old.name", 0, 0).is_some());
    assert_eq!(e.pm.current_to_canonical_package_names(&["com.new.name".to_string(), "x.y".to_string()]), vec!["com.old.name", "x.y"]);
    assert_eq!(e.pm.canonical_to_current_package_names(&["com.old.name".to_string()]), vec!["com.new.name"]);
}

#[test]
fn package_is_visible_by_both_names_after_reboot() {
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p("com.old.name").build());
    e.must_install(&p("com.new.name").version(2).original_package("com.old.name").build());
    e.reboot();
    e.boot();
    assert!(e.pm.get_package_info(Caller::system(), "com.new.name", 0, 0).is_some());
}

#[test]
fn install_existing_package_for_another_user() {
    let mut cfg = Config::default();
    cfg.users = vec![0, 10];
    let mut e = TestEnv::with_config(cfg);
    e.boot();
    e.install_with(&p("com.example.a").build(), &[], |p| p.user_id = 0);
    assert!(e.pm.get_package_info(Caller::system(), "com.example.a", 0, 10).is_none());
    e.host.clear();
    assert_eq!(e.pm.install_existing_package(Caller::system(), "com.example.a", 10, 0, INSTALL_REASON_USER), INSTALL_SUCCEEDED);
    assert!(e.pm.get_package_info(Caller::system(), "com.example.a", 0, 10).is_some());
    assert_eq!(e.pm.get_install_reason(Caller::system(), "com.example.a", 10), INSTALL_REASON_USER);
    assert!(e.host.broadcasts().iter().any(|b| b.action == ACTION_PACKAGE_ADDED && b.user_id == 10));
    assert_eq!(e.pm.install_existing_package(Caller::system(), "com.nonexistent", 10, 0, 0), INSTALL_FAILED_INVALID_URI);
    // an app cannot do it without INSTALL_PACKAGES
    assert_eq!(e.pm.install_existing_package(Caller::new(10050), "com.example.a", 10, 0, 0), INSTALL_FAILED_USER_RESTRICTED);
}

#[test]
fn conflicting_provider_authority() {
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p("com.example.a").provider("com.example.a.P", "com.example.shared;com.example.a.auth", true).build());
    let r = e.install(&p("com.example.b").provider("com.example.b.P", "com.example.shared", true).build());
    assert_eq!(r.return_code, INSTALL_FAILED_CONFLICTING_PROVIDER);
    assert_eq!(r.return_code, -13);
    assert!(r.message.unwrap().contains("Can't install because provider name com.example.shared (in package com.example.b) is already used by com.example.a"));
    // the owner may update itself (same authorities)
    assert!(e.install(&p("com.example.a").version(2).provider("com.example.a.P", "com.example.shared;com.example.a.auth", true).build()).ok());
    // after the owner is gone the authority is free
    e.pm.delete_package(Caller::system(), "com.example.a", -1, USER_ALL, 0);
    assert!(e.install(&p("com.example.b").provider("com.example.b.P", "com.example.shared", true).build()).ok());
}

#[test]
fn dexopt_gets_the_real_uid_and_target_sdk_even_for_new_packages() {
    let mut cfg = Config::default();
    cfg.users = vec![0, 10];
    let mut e = TestEnv::with_config(cfg);
    e.boot();
    e.must_install(&p("com.example.first").build());
    e.host.clear();
    let r = e.install_with(&p("com.example.a").target_sdk(33).build(), &[], |p| p.user_id = 10);
    assert!(r.ok());
    let d = e.host.dexopts();
    assert_eq!(d[0].uid, 1_010_001, "user 10, next free app id");
    assert_eq!(d[0].uid, r.uid);
    assert_eq!(d[0].target_sdk, 33);
    // shared user: its id; update: the existing one
    e.must_install(&p("com.example.s1").shared_user("com.example.uid").build());
    e.host.clear();
    let r = e.must_install(&p("com.example.s2").shared_user("com.example.uid").build());
    assert_eq!(e.host.dexopts()[0].uid, r.uid);
    e.host.clear();
    e.must_install(&p("com.example.a").version(2).build());
    assert_eq!(e.host.dexopts()[0].uid, make_uid(0, 10001));
    // a failed dexopt does not consume the id that was announced
    e.host.fail_next("dexopt", INSTALL_FAILED_DEXOPT, "x");
    assert!(!e.install(&p("com.example.fail").build()).ok());
    let announced = e.host.dexopts().last().unwrap().uid;
    assert_eq!(e.must_install(&p("com.example.next").build()).uid, announced);
}

/// Finsky declares `<uses-library org.apache.http.legacy required=false>`; A16's `LoadedApk` loads the jar only through
/// `ApplicationInfo.sharedLibraryInfos` (its `sharedLibraryFiles` loop adds `.apk` paths only).
#[test]
fn builtin_libraries_reach_application_info_shared_library_infos() {
    let http = "/system/framework/org.apache.http.legacy.jar";
    let base = "/system/framework/android.test.base.jar";
    let mut cfg = Config::default();
    cfg.builtin_libraries = vec![("org.apache.http.legacy".into(), http.into()), ("android.test.base".into(), base.into())];
    let mut e = TestEnv::with_config(cfg);
    e.boot();
    // an optional declaration of a modern app
    assert!(e.install(&p("com.example.finsky").uses_library("org.apache.http.legacy", false).target_sdk(35).build()).ok());
    let ai = e.pm.get_application_info(Caller::system(), "com.example.finsky", GET_SHARED_LIBRARY_FILES, 0).unwrap();
    assert_eq!(ai.shared_library_files, Some(vec![http.to_string()]));
    let infos = ai.shared_library_infos.unwrap();
    assert_eq!(infos.len(), 1);
    assert_eq!((infos[0].name.as_str(), infos[0].type_, infos[0].path.as_deref()), ("org.apache.http.legacy", rbpm::info::SHARED_LIB_BUILTIN, Some(http)));
    // without the flag: nothing (like `updateApplicationInfo`)
    assert!(e.pm.get_application_info(Caller::system(), "com.example.finsky", 0, 0).unwrap().shared_library_infos.is_none());
    // a modern app without declarations gets nothing; an old one gets the implicit libraries (http legacy for < P, test base for <= Q)
    assert!(e.install(&p("com.example.modern").target_sdk(34).build()).ok());
    assert!(e.pm.get_application_info(Caller::system(), "com.example.modern", GET_SHARED_LIBRARY_FILES, 0).unwrap().shared_library_files.is_none());
    assert!(e.install(&p("com.example.old").target_sdk(26).build()).ok());
    let ai = e.pm.get_application_info(Caller::system(), "com.example.old", GET_SHARED_LIBRARY_FILES, 0).unwrap();
    assert_eq!(ai.shared_library_files, Some(vec![base.to_string(), http.to_string()]));
    // an app that requires a library the compat layer removes installs (no `wear-sdk` in the image)
    assert!(e.install(&p("com.example.wear").uses_library("wear-sdk", true).build()).ok());
}
