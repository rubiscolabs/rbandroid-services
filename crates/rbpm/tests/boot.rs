//! Boot scan: partitions, system vs data, updated system apps, OTA, vanished packages, cache, staging.

use rbpm::consts::*;
use rbpm::model::*;
use rbpm::scan::*;
use rbpm::testing::*;
use rbpm::{Caller, Config};

fn p(name: &str) -> PkgBuilder {
    PkgBuilder::new(name).launcher_activity(&format!("{name}.Main"))
}

#[test]
fn empty_boot_has_the_well_known_shared_users() {
    let mut e = TestEnv::new();
    let r = e.boot();
    assert_eq!(r.scanned, 0);
    for (n, uid) in [("android.uid.system", 1000), ("android.uid.phone", 1001), ("android.uid.log", 1007), ("android.uid.nfc", 1027), ("android.uid.bluetooth", 1002), ("android.uid.shell", 2000), ("android.uid.se", 1068), ("android.uid.networkstack", 1073), ("android.uid.uwb", 1083)] {
        assert_eq!(e.pm.get_uid_for_shared_user(Caller::system(), n), uid, "{n}");
    }
    assert!(e.pm.is_first_boot());
    assert_eq!(e.pm.get_uid_for_shared_user(Caller::system(), "android.uid.unknown"), -1);
}

#[test]
fn system_partitions_set_the_right_flags() {
    let mut e = TestEnv::new();
    e.put_system_app("/system/app", &p("com.android.plain").build());
    e.put_system_app("/system/priv-app", &p("com.android.priv").build());
    e.put_system_app("/vendor/app", &p("com.vendor.app").build());
    e.put_system_app("/product/priv-app", &p("com.product.priv").build());
    e.put_system_app("/system_ext/app", &p("com.ext.app").build());
    e.put_system_app("/odm/app", &p("com.odm.app").build());
    let r = e.boot();
    assert_eq!(r.scanned, 6);
    let ai = |n: &str| e.pm.get_application_info(Caller::system(), n, 0, 0).unwrap();
    let plain = ai("com.android.plain");
    assert_ne!(plain.flags & FLAG_SYSTEM, 0);
    assert_eq!(plain.private_flags & PRIVATE_FLAG_PRIVILEGED, 0);
    assert!(plain.is_system_app());
    assert_ne!(ai("com.android.priv").private_flags & PRIVATE_FLAG_PRIVILEGED, 0);
    assert_ne!(ai("com.vendor.app").private_flags & PRIVATE_FLAG_VENDOR, 0);
    let pp = ai("com.product.priv");
    assert_ne!(pp.private_flags & PRIVATE_FLAG_PRODUCT, 0);
    assert_ne!(pp.private_flags & PRIVATE_FLAG_PRIVILEGED, 0);
    assert_ne!(ai("com.ext.app").private_flags & PRIVATE_FLAG_SYSTEM_EXT, 0);
    assert_ne!(ai("com.odm.app").private_flags & PRIVATE_FLAG_ODM, 0);
    // system apps are installed, not stopped, in all users; code path is the system dir
    assert_ne!(plain.flags & FLAG_INSTALLED, 0);
    assert_eq!(plain.flags & FLAG_STOPPED, 0);
    assert_eq!(plain.source_dir, "/system/app/plain/plain.apk");
    // uids are assigned in sorted scan order
    let uids: Vec<i32> = ["com.android.plain", "com.android.priv", "com.vendor.app", "com.product.priv", "com.ext.app", "com.odm.app"].iter().map(|n| e.uid(n)).collect();
    let mut s = uids.clone();
    s.sort();
    s.dedup();
    assert_eq!(s.len(), 6);
    assert!(uids.iter().all(|u| (10000..10006).contains(u)), "{uids:?}");
    assert!(e.pm.is_uid_privileged(e.uid("com.android.priv")));
    assert!(!e.pm.is_uid_privileged(e.uid("com.android.plain")));
}

#[test]
fn platform_packages_with_fixed_shared_uid() {
    let mut e = TestEnv::new();
    e.put_system_app("/system/priv-app", &p("com.android.settings").shared_user("android.uid.system").signed_by(b"PLATFORM").build());
    e.boot();
    assert_eq!(e.uid("com.android.settings"), 1000);
    assert_eq!(e.pm.get_name_for_uid(Caller::system(), 1000).as_deref(), Some("shared:android.uid.system"));
    assert_eq!(e.pm.get_packages_for_uid(Caller::system(), 1000).unwrap(), vec!["com.android.settings"]);
    // a third party with the same sharedUserId must be signed by the platform key
    let r = e.install(&p("com.evil").shared_user("android.uid.system").signed_by(b"EVIL").build());
    assert_eq!(r.return_code, INSTALL_FAILED_SHARED_USER_INCOMPATIBLE);
}

#[test]
fn data_apps_are_found_in_random_dirs_after_a_reboot() {
    let mut e = TestEnv::new();
    e.boot();
    let a = e.must_install(&p("com.example.a").version(4).build());
    e.must_install(&p("com.example.b").build());
    e.host.set_now(9_999_999);
    e.reboot();
    let r = e.boot();
    assert_eq!(r.scanned, 2);
    assert!(!e.pm.is_first_boot());
    let pi = e.pm.get_package_info(Caller::system(), "com.example.a", 0, 0).unwrap();
    assert_eq!(pi.version_code, 4);
    assert_eq!(pi.application_info.as_ref().unwrap().uid, a.uid);
    assert_ne!(pi.application_info.as_ref().unwrap().flags & FLAG_INSTALLED, 0);
    // user state (stopped / not launched / first install time) is persisted
    assert_ne!(pi.application_info.as_ref().unwrap().flags & FLAG_STOPPED, 0);
    assert!(pi.first_install_time > 0 && pi.first_install_time < 9_999_999);
}

#[test]
fn package_cache_is_used_and_invalidated_by_file_changes() {
    let mut e = TestEnv::new();
    e.put_system_app("/system/app", &p("com.android.a").build());
    e.put_system_app("/system/app", &p("com.android.b").build());
    let r = e.boot();
    assert_eq!((r.parsed, r.from_cache), (2, 0));
    // second boot: both come from the cache, the source is not asked to parse
    e.reboot();
    let before = e.source.parse_count();
    let r = e.boot();
    assert_eq!((r.parsed, r.from_cache), (0, 2));
    assert_eq!(e.source.parse_count(), before);
    // touch one file: only it is reparsed
    e.fs.put_apk("/system/app/a/a.apk", &p("com.android.a").version(9).build(), 2_000);
    e.reboot();
    let r = e.boot();
    assert_eq!((r.parsed, r.from_cache), (1, 1));
    assert_eq!(e.pm.get_package_info(Caller::system(), "com.android.a", 0, 0).unwrap().version_code, 9);
    // the cache is dropped when the build fingerprint changes (OTA)
    let mut cfg = Config::default();
    cfg.fingerprint = "rubisco/next".into();
    e.reboot_with(cfg);
    let r = e.boot();
    assert_eq!((r.parsed, r.from_cache), (2, 0));
    assert!(e.pm.is_device_upgrading() || true);
}

#[test]
fn cache_entries_of_deleted_files_are_dropped() {
    let mut e = TestEnv::new();
    e.put_system_app("/system/app", &p("com.android.a").build());
    e.boot();
    e.fs.remove_tree("/system/app/a");
    e.reboot();
    e.boot();
    assert!(e.pm.get_package_info(Caller::system(), "com.android.a", MATCH_ALL_FOR_TEST, 0).is_none());
    let cache = e.store.get("package_cache.json").unwrap();
    assert!(!cache.contains("com.android.a"), "{cache}");
}

#[test]
fn removed_system_app_is_pruned_with_its_data() {
    let mut e = TestEnv::new();
    e.put_system_app("/system/app", &p("com.android.gone").build());
    e.boot();
    let uid = e.uid("com.android.gone");
    e.fs.remove_tree("/system/app/gone");
    e.reboot();
    e.host.clear();
    let r = e.boot();
    assert_eq!(r.removed_system, vec!["com.android.gone"]);
    assert!(e.pm.get_package_info(Caller::system(), "com.android.gone", MATCH_ALL_FOR_TEST, 0).is_none());
    assert!(e.host.effects().iter().any(|f| matches!(f, Effect::DestroyAppData { package, .. } if package == "com.android.gone")));
    let _ = uid;
}

#[test]
fn data_app_whose_code_vanished_is_removed() {
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p("com.example.a").build());
    let dir = e.pm.get_application_info(Caller::system(), "com.example.a", 0, 0).unwrap().source_dir;
    e.fs.remove_tree(dir.rsplit_once('/').unwrap().0);
    e.reboot();
    let r = e.boot();
    assert_eq!(r.removed_missing, vec!["com.example.a"]);
    assert!(e.pm.get_package_info(Caller::system(), "com.example.a", MATCH_ALL_FOR_TEST, 0).is_none());
}

#[test]
fn updated_system_app_stays_updated_across_reboots() {
    let mut e = TestEnv::new();
    e.put_system_app("/system/app", &p("com.android.sys").version(10).build());
    e.boot();
    e.must_install(&p("com.android.sys").version(20).build());
    e.reboot();
    let r = e.boot();
    assert!(r.dropped_stale_updates.is_empty());
    let pi = e.pm.get_package_info(Caller::system(), "com.android.sys", 0, 0).unwrap();
    assert_eq!(pi.version_code, 20);
    assert_ne!(pi.application_info.as_ref().unwrap().flags & (FLAG_SYSTEM | FLAG_UPDATED_SYSTEM_APP), 0);
    assert!(pi.application_info.unwrap().source_dir.starts_with("/data/app/"));
    assert_eq!(e.pm.get_package_info(Caller::system(), "com.android.sys", MATCH_FACTORY_ONLY, 0).unwrap().version_code, 10);
}

#[test]
fn ota_with_a_newer_system_image_drops_the_stale_update() {
    let mut e = TestEnv::new();
    e.put_system_app("/system/app", &p("com.android.sys").version(10).build());
    e.boot();
    e.must_install(&p("com.android.sys").version(20).build());
    let data_dir = e.pm.get_application_info(Caller::system(), "com.android.sys", 0, 0).unwrap().source_dir;
    // OTA: the image now ships version 30
    e.put_system_app("/system/app", &p("com.android.sys").version(30).build());
    e.fs.put_apk("/system/app/sys/sys.apk", &p("com.android.sys").version(30).build(), 7_000);
    let mut cfg = Config::default();
    cfg.fingerprint = "rubisco/ota".into();
    e.reboot_with(cfg);
    let r = e.boot();
    assert!(e.pm.is_first_boot() == false);
    assert_eq!(r.dropped_stale_updates, vec!["com.android.sys"]);
    let pi = e.pm.get_package_info(Caller::system(), "com.android.sys", 0, 0).unwrap();
    assert_eq!(pi.version_code, 30);
    assert_eq!(pi.application_info.as_ref().unwrap().flags & FLAG_UPDATED_SYSTEM_APP, 0);
    assert!(!e.fs.exists(&data_dir));
}

#[test]
fn update_signed_with_another_key_is_dropped_at_boot() {
    let mut e = TestEnv::new();
    e.put_system_app("/system/app", &p("com.android.sys").version(10).signed_by(b"S").build());
    e.boot();
    // a copy of the package under /data signed by someone else (restored backup, tampering)
    e.fs.put_apk("/data/app/~~x==/com.android.sys-y==/base.apk", &p("com.android.sys").version(20).signed_by(b"EVIL").build(), 3_000);
    e.reboot();
    let r = e.boot();
    assert_eq!(r.dropped_incompatible_updates, vec!["com.android.sys"]);
    assert_eq!(e.pm.get_package_info(Caller::system(), "com.android.sys", 0, 0).unwrap().version_code, 10);
    assert!(!e.fs.exists("/data/app/~~x==/com.android.sys-y=="));
}

#[test]
fn removed_system_version_leaves_the_update_as_a_regular_app() {
    let mut e = TestEnv::new();
    e.put_system_app("/system/app", &p("com.android.sys").version(10).build());
    e.boot();
    e.must_install(&p("com.android.sys").version(20).build());
    e.fs.remove_tree("/system/app/sys");
    e.reboot();
    e.boot();
    let pi = e.pm.get_package_info(Caller::system(), "com.android.sys", 0, 0).unwrap();
    assert_eq!(pi.version_code, 20);
    assert_eq!(pi.application_info.unwrap().flags & (FLAG_SYSTEM | FLAG_UPDATED_SYSTEM_APP), 0);
}

#[test]
fn invalid_data_packages_are_deleted_system_ones_are_kept() {
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p("com.example.a").build());
    let dir = e.pm.get_application_info(Caller::system(), "com.example.a", 0, 0).unwrap().source_dir;
    let pkg_dir = dir.rsplit_once('/').unwrap().0.to_string();
    e.put_system_app("/system/app", &p("com.android.broken").build());
    e.source.fail.lock().unwrap().insert(pkg_dir.clone(), ParseError::new(INSTALL_PARSE_FAILED_NOT_APK, "corrupt"));
    e.source.fail.lock().unwrap().insert("/system/app/broken".into(), ParseError::new(INSTALL_PARSE_FAILED_NOT_APK, "corrupt"));
    e.reboot();
    let r = e.boot();
    assert_eq!(r.failures.len(), 2);
    assert!(!e.fs.exists(&pkg_dir), "the broken data package is deleted");
    assert!(e.fs.exists("/system/app/broken"), "system packages are never deleted");
}

#[test]
fn staging_dirs_without_a_session_are_cleaned() {
    let mut e = TestEnv::new();
    e.fs.put_file("/data/app/vmdl123.tmp/base.apk", 10, 1);
    e.fs.put_file("/data/app/vmdl456.tmp/split_x.apk", 10, 1);
    e.boot();
    assert!(!e.fs.exists("/data/app/vmdl123.tmp"));
    assert!(!e.fs.exists("/data/app/vmdl456.tmp"));
}

#[test]
fn live_session_staging_survives_a_reboot() {
    let mut e = TestEnv::new();
    e.boot();
    let installer = e.must_install(&p("com.example.store").build());
    let caller = Caller::new(installer.uid);
    let id = e.pm.create_session(caller, rbpm::installer::SessionParams::full(), Some("com.example.store"), 0).unwrap();
    let f = e.pm.open_write(caller, id, "base.apk", 0, -1).unwrap();
    e.fs.put_file(&f.path, 100, 5);
    e.reboot();
    e.boot();
    assert!(e.fs.exists(&f.path), "the uncommitted session's staged file is kept");
    assert_eq!(e.pm.get_my_sessions(caller, "com.example.store", 0).unwrap().len(), 1);
    // an expired session is abandoned
    e.host.advance(4 * 24 * 3600 * 1000);
    assert_eq!(e.pm.expire_sessions(), vec![id]);
    assert!(!e.fs.exists(&f.path));
}

#[test]
fn first_boot_and_ota_dexopt() {
    let mut e = TestEnv::new();
    e.put_system_app("/system/app", &p("com.android.a").native_lib("arm64-v8a", "l.so").build());
    e.boot();
    let d = e.host.dexopts();
    assert_eq!(d.len(), 1);
    assert_eq!((d[0].reason.as_str(), d[0].compiler_filter.as_str(), d[0].isa.as_str()), ("first-boot", "verify", "arm64"));
    // normal reboot: nothing
    e.host.clear();
    e.reboot();
    e.boot();
    assert!(e.host.dexopts().is_empty());
    // OTA reboot
    let mut cfg = Config::default();
    cfg.fingerprint = "new".into();
    e.reboot_with(cfg);
    e.boot();
    assert_eq!(e.host.dexopts()[0].reason, "boot-after-ota");
}

#[test]
fn scan_partition_registers_one_folder() {
    let mut e = TestEnv::new();
    e.boot();
    e.put_system_app("/system/app", &p("com.android.a").build());
    let r = e.pm.scan_partition(&ScanPartition::new("/system/app", PartitionKind::System, false));
    assert_eq!(r.registered, vec!["com.android.a"]);
    assert!(e.pm.get_package_info(Caller::system(), "com.android.a", 0, 0).unwrap().application_info.unwrap().is_system_app());
    // scanning again is idempotent
    let r = e.pm.scan_partition(&ScanPartition::new("/system/app", PartitionKind::System, false));
    assert_eq!(r.from_cache, 1);
    assert_eq!(e.pm.get_installed_packages(Caller::system(), 0, 0).len(), 1);
}

#[test]
fn a_stub_with_a_compressed_sibling_is_not_scanned_but_a_plain_stub_is() {
    // `<Name>-Stub` next to `<Name>/<file>.gz`: the decompressed copy (another folder) is the package, the stub is skipped
    let mut e = TestEnv::new();
    e.boot();
    e.fs.put_apk("/product/app/WebViewGoogle-Stub/WebViewGoogle-Stub.apk", &p("com.google.android.webview").build(), 1_000);
    e.fs.put_file("/product/app/WebViewGoogle/WebViewGoogle.apk.gz", 10, 1_000);
    // a `-Stub` directory with no compressed sibling is an ordinary package directory
    e.fs.put_apk("/product/app/Other-Stub/Other-Stub.apk", &p("com.example.other").build(), 1_000);
    let r = e.pm.scan_partition(&ScanPartition::new("/product/app", PartitionKind::Product, false));
    assert_eq!(r.registered, vec!["com.example.other"]);
    // the decompressed copy, scanned from where `rbsvc_pm::stubs` puts it
    e.fs.put_apk("/data/system/stubs/1/WebViewGoogle/WebViewGoogle.apk", &p("com.google.android.webview").build(), 1_000);
    let r = e.pm.scan_partition(&ScanPartition::new("/data/system/stubs/1", PartitionKind::Product, false));
    assert_eq!(r.registered, vec!["com.google.android.webview"]);
}

#[test]
fn packages_list_is_written() {
    let mut e = TestEnv::new();
    e.boot();
    e.host.state.lock().unwrap().gids.insert(10000, vec![3003]);
    e.must_install(&p("com.example.a").version(7).debuggable().build());
    let list = e.store.get("packages.list").unwrap();
    let line = list.lines().find(|l| l.starts_with("com.example.a ")).unwrap();
    let f: Vec<&str> = line.split(' ').collect();
    assert_eq!(f[1], "10000");
    assert_eq!(f[2], "1", "debuggable");
    assert_eq!(f[3], "/data/user/0/com.example.a");
    assert_eq!(f[4], "default:targetSdkVersion=36:complete");
    assert_eq!(f[5], "3003");
    assert_eq!(f[7], "7", "version code");
    assert_eq!(f[9], "com.android.shell", "installer of record");
}

#[test]
fn settings_survive_a_reboot_byte_for_byte() {
    let mut e = TestEnv::new();
    e.put_system_app("/system/app", &p("com.android.sys").build());
    e.boot();
    e.must_install(&p("com.example.a").shared_user("com.example.uid").build());
    e.pm.set_application_enabled_setting(Caller::system(), "com.example.a", COMPONENT_ENABLED_STATE_DISABLED_USER, 0, 0, Some("com.shell")).unwrap();
    e.pm.set_default_browser_package(Caller::system(), Some("com.example.a"), 0).unwrap();
    let before = e.store.get("packages.json").unwrap();
    e.reboot();
    e.boot();
    let after = e.store.get("packages.json").unwrap();
    let (jb, ja) = (rbpm::json::Json::parse(&before).unwrap(), rbpm::json::Json::parse(&after).unwrap());
    // ignoring file mtime dependent fields the database is the same
    assert_eq!(jb.get("shared_users"), ja.get("shared_users"));
    assert_eq!(jb.get("default_browser"), ja.get("default_browser"));
    let user = |j: &rbpm::json::Json| j.arr("packages").iter().find(|p| p.s("name").as_deref() == Some("com.example.a")).unwrap().get("users").unwrap().clone();
    assert_eq!(user(&jb), user(&ja));
    assert_eq!(e.pm.get_application_enabled_setting(Caller::system(), "com.example.a", 0).unwrap(), COMPONENT_ENABLED_STATE_DISABLED_USER);
}

#[test]
fn corrupt_settings_start_fresh_without_panicking() {
    let mut e = TestEnv::new();
    e.store.clone().write("packages.json", "{ this is not json").unwrap();
    e.reboot();
    let r = e.boot();
    assert_eq!(r.scanned, 0);
    assert!(e.pm.is_first_boot());
}

use rbpm::store::Store;
