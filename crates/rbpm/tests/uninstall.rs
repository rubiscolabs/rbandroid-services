//! Uninstall scenarios (`DeletePackageHelper`, `RemovePackageHelper`).

use rbpm::consts::*;
use rbpm::intent::*;
use rbpm::model::*;
use rbpm::testing::*;
use rbpm::{Caller, Config};

fn p(name: &str) -> PkgBuilder {
    PkgBuilder::new(name).launcher_activity(&format!("{name}.Main"))
}

fn two_users() -> TestEnv {
    let mut cfg = Config::default();
    cfg.users = vec![0, 10];
    let mut e = TestEnv::with_config(cfg);
    e.boot();
    e
}

#[test]
fn uninstall_removes_everything_and_sends_the_removed_broadcasts() {
    let mut e = TestEnv::new();
    e.boot();
    let r = e.must_install(&p("com.example.a").build());
    let dir = e.pm.get_application_info(Caller::system(), "com.example.a", 0, 0).unwrap().source_dir;
    e.host.clear();
    let d = e.pm.delete_package(Caller::system(), "com.example.a", -1, USER_ALL, 0);
    assert_eq!(d.code, DELETE_SUCCEEDED);
    assert!(e.pm.get_package_info(Caller::system(), "com.example.a", MATCH_ALL_FOR_TEST, 0).is_none());
    assert!(!e.fs.exists(&dir), "code removed");
    let fx = e.host.effects();
    assert!(fx.iter().any(|f| matches!(f, Effect::DestroyAppData { package, user_id: 0, .. } if package == "com.example.a")));
    assert!(fx.iter().any(|f| matches!(f, Effect::RemovePermissions { package, app_id: 10000, .. } if package == "com.example.a")));
    assert_eq!(e.host.kills(), vec![("com.example.a".to_string(), r.uid)]);
    let actions = e.host.broadcast_actions();
    assert_eq!(actions, vec![ACTION_PACKAGE_REMOVED, ACTION_PACKAGE_FULLY_REMOVED, ACTION_UID_REMOVED]);
    let b = e.host.broadcasts();
    assert!(b[0].flag(EXTRA_DATA_REMOVED) && b[0].flag(EXTRA_REMOVED_FOR_ALL_USERS));
    assert_eq!(b[0].int(EXTRA_UID), Some(r.uid));
    assert!(b[2].data_package.is_none());
}

#[test]
fn freed_uids_are_not_reused_until_the_next_boot() {
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p("com.example.a").build());
    e.must_install(&p("com.example.b").build());
    e.pm.delete_package(Caller::system(), "com.example.a", -1, USER_ALL, 0);
    // 10000 is free but the allocator moved on (`AppIdSettingMap.setFirstAvailableAppId`)
    assert_eq!(e.must_install(&p("com.example.c").build()).uid, 10002);
    // after a restart the hole is reused
    e.reboot();
    e.boot();
    assert_eq!(e.must_install(&p("com.example.d").build()).uid, 10000);
}

#[test]
fn delete_keep_data_retains_the_setting_and_uid() {
    let mut e = TestEnv::new();
    e.boot();
    let r = e.must_install(&p("com.example.a").version(5).build());
    e.host.clear();
    assert_eq!(e.pm.delete_package(Caller::system(), "com.example.a", -1, USER_ALL, DELETE_KEEP_DATA).code, DELETE_SUCCEEDED);
    // no data destroyed, no FULLY_REMOVED / UID_REMOVED
    assert!(!e.host.effects().iter().any(|f| matches!(f, Effect::DestroyAppData { .. })));
    assert_eq!(e.host.broadcast_actions(), vec![ACTION_PACKAGE_REMOVED]);
    assert!(!e.host.broadcasts()[0].flag(EXTRA_DATA_REMOVED));
    // invisible to normal queries, visible with MATCH_UNINSTALLED_PACKAGES (data exists)
    assert!(e.pm.get_package_info(Caller::system(), "com.example.a", 0, 0).is_none());
    let pi = e.pm.get_package_info(Caller::system(), "com.example.a", MATCH_UNINSTALLED_PACKAGES, 0).unwrap();
    assert_eq!(pi.version_code, 5);
    assert_eq!(pi.application_info.unwrap().flags & FLAG_INSTALLED, 0);
    assert_eq!(e.uid("com.example.a"), r.uid);
    // not in getInstalledPackages(0) but in MATCH_UNINSTALLED_PACKAGES
    assert!(e.pm.get_installed_packages(Caller::system(), 0, 0).iter().all(|p| p.package_name != "com.example.a"));
    assert!(e.pm.get_installed_packages(Caller::system(), MATCH_UNINSTALLED_PACKAGES, 0).iter().any(|p| p.package_name == "com.example.a"));
    // reinstalling takes over the data: same uid, downgrade check against the kept version
    assert_eq!(e.install(&p("com.example.a").version(4).build()).return_code, INSTALL_FAILED_VERSION_DOWNGRADE);
    let again = e.must_install(&p("com.example.a").version(6).build());
    assert_eq!(again.uid, r.uid);
    assert!(e.pm.get_package_info(Caller::system(), "com.example.a", 0, 0).is_some());
    // keep-data setting survives a restart
    e.pm.delete_package(Caller::system(), "com.example.a", -1, USER_ALL, DELETE_KEEP_DATA);
    e.reboot();
    e.boot();
    assert!(e.pm.get_package_info(Caller::system(), "com.example.a", MATCH_UNINSTALLED_PACKAGES, 0).is_some());
}

#[test]
fn removing_for_one_user_keeps_the_package_for_the_others() {
    let mut e = two_users();
    e.must_install(&p("com.example.a").build());
    e.host.clear();
    let d = e.pm.delete_package(Caller::system(), "com.example.a", -1, 10, 0);
    assert_eq!(d.code, DELETE_SUCCEEDED);
    assert!(e.pm.get_package_info(Caller::system(), "com.example.a", 0, 10).is_none());
    assert!(e.pm.get_package_info(Caller::system(), "com.example.a", 0, 0).is_some());
    let b = e.host.broadcasts();
    assert_eq!(b.len(), 2);
    assert_eq!(b[0].action, ACTION_PACKAGE_REMOVED);
    assert_eq!(b[0].user_id, 10);
    assert!(!b[0].flag(EXTRA_REMOVED_FOR_ALL_USERS));
    assert!(e.host.effects().iter().any(|f| matches!(f, Effect::DestroyAppData { user_id: 10, .. })));
    assert!(!e.host.effects().iter().any(|f| matches!(f, Effect::DestroyAppData { user_id: 0, .. })));
    // deleting for the last user removes it for real
    assert_eq!(e.pm.delete_package(Caller::system(), "com.example.a", -1, 0, 0).code, DELETE_SUCCEEDED);
    assert!(e.pm.get_package_info(Caller::system(), "com.example.a", MATCH_ALL_FOR_TEST, 0).is_none());
}

#[test]
fn delete_all_users_removes_it_everywhere() {
    let mut e = two_users();
    e.must_install(&p("com.example.a").build());
    assert_eq!(e.pm.delete_package(Caller::system(), "com.example.a", -1, 0, DELETE_ALL_USERS).code, DELETE_SUCCEEDED);
    assert!(e.pm.get_package_info(Caller::system(), "com.example.a", MATCH_ALL_FOR_TEST, 10).is_none());
}

#[test]
fn unknown_wrong_version_and_blocked() {
    let mut e = TestEnv::new();
    e.boot();
    let d = e.pm.delete_package(Caller::system(), "com.nonexistent", -1, USER_ALL, 0);
    assert_eq!(d.code, DELETE_FAILED_INTERNAL_ERROR);
    e.must_install(&p("com.example.a").version(3).build());
    assert_eq!(e.pm.delete_package(Caller::system(), "com.example.a", 2, USER_ALL, 0).code, DELETE_FAILED_INTERNAL_ERROR);
    assert!(e.pm.set_block_uninstall(Caller::system(), "com.example.a", true, 0).unwrap());
    assert!(e.pm.get_block_uninstall("com.example.a", 0));
    assert_eq!(e.pm.delete_package(Caller::system(), "com.example.a", 3, USER_ALL, 0).code, DELETE_FAILED_OWNER_BLOCKED);
    e.pm.set_block_uninstall(Caller::system(), "com.example.a", false, 0).unwrap();
    assert_eq!(e.pm.delete_package(Caller::system(), "com.example.a", 3, USER_ALL, 0).code, DELETE_SUCCEEDED);
    // callers need DELETE_PACKAGES
    e.must_install(&p("com.example.b").build());
    let app = e.must_install(&p("com.example.deleter").query_all_packages().build());
    assert_eq!(e.pm.delete_package(Caller::new(app.uid), "com.example.b", -1, USER_ALL, 0).code, DELETE_FAILED_INTERNAL_ERROR);
    e.host.grant_uid_permission(app.uid, "android.permission.DELETE_PACKAGES");
    assert_eq!(e.pm.delete_package(Caller::new(app.uid), "com.example.b", -1, USER_ALL, 0).code, DELETE_SUCCEEDED);
}

#[test]
fn library_providers_cannot_be_removed_while_used() {
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p("com.example.lib").declares_library("org.lib", LIB_DYNAMIC, -1).build());
    e.must_install(&p("com.example.user").uses_library("org.lib", true).build());
    let d = e.pm.delete_package(Caller::system(), "com.example.lib", -1, USER_ALL, 0);
    assert_eq!(d.code, DELETE_FAILED_USED_SHARED_LIBRARY);
    assert_eq!(d.code, -6);
    e.pm.delete_package(Caller::system(), "com.example.user", -1, USER_ALL, 0);
    assert_eq!(e.pm.delete_package(Caller::system(), "com.example.lib", -1, USER_ALL, 0).code, DELETE_SUCCEEDED);
}

#[test]
fn system_apps_cannot_be_deleted_for_all_users() {
    let mut e = two_users();
    e.put_system_app("/system/app", &p("com.android.sys").build());
    e.reboot();
    e.boot();
    let d = e.pm.delete_package(Caller::system(), "com.android.sys", -1, USER_ALL, 0);
    assert_eq!(d.code, DELETE_FAILED_INTERNAL_ERROR);
    assert!(d.message.unwrap().contains("Attempt to delete unknown system package"));
    assert_eq!(e.pm.delete_package(Caller::system(), "com.android.sys", -1, 0, DELETE_ALL_USERS | DELETE_SYSTEM_APP).code, DELETE_FAILED_INTERNAL_ERROR);
    // without DELETE_SYSTEM_APP even a single user is refused
    assert_eq!(e.pm.delete_package(Caller::system(), "com.android.sys", -1, 10, 0).code, DELETE_FAILED_INTERNAL_ERROR);
    // for one user with DELETE_SYSTEM_APP it is allowed
    assert_eq!(e.pm.delete_package(Caller::system(), "com.android.sys", -1, 10, DELETE_SYSTEM_APP).code, DELETE_SUCCEEDED);
    assert!(e.pm.get_package_info(Caller::system(), "com.android.sys", 0, 10).is_none());
    assert!(e.pm.get_package_info(Caller::system(), "com.android.sys", 0, 0).is_some());
    // but it is still "known": MATCH_UNINSTALLED_PACKAGES finds a system package even when uninstalled
    assert!(e.pm.get_package_info(Caller::system(), "com.android.sys", MATCH_UNINSTALLED_PACKAGES, 10).is_some());
    // installExistingPackage brings it back
    assert_eq!(e.pm.install_existing_package(Caller::system(), "com.android.sys", 10, 0, INSTALL_REASON_USER), INSTALL_SUCCEEDED);
    assert!(e.pm.get_package_info(Caller::system(), "com.android.sys", 0, 10).is_some());
}

#[test]
fn uninstalling_an_updated_system_app_reverts_to_the_system_version() {
    let mut e = TestEnv::new();
    e.put_system_app("/system/app", &p("com.android.sys").version(10).build());
    e.boot();
    let sys_dir = e.pm.get_application_info(Caller::system(), "com.android.sys", 0, 0).unwrap().source_dir;
    assert!(sys_dir.starts_with("/system/app/"));
    // update from /data
    e.must_install(&p("com.android.sys").version(20).build());
    let pi = e.pm.get_package_info(Caller::system(), "com.android.sys", 0, 0).unwrap();
    assert_eq!(pi.version_code, 20);
    assert_ne!(pi.application_info.as_ref().unwrap().flags & FLAG_UPDATED_SYSTEM_APP, 0);
    assert_ne!(pi.application_info.as_ref().unwrap().flags & FLAG_SYSTEM, 0);
    let data_dir = pi.application_info.unwrap().source_dir;
    assert!(data_dir.starts_with("/data/app/"));
    // MATCH_FACTORY_ONLY shows the system version
    let f = e.pm.get_package_info(Caller::system(), "com.android.sys", MATCH_FACTORY_ONLY, 0).unwrap();
    assert_eq!(f.version_code, 10);
    // downgrade below the preloaded version is refused even when permitted for the data version
    let r = e.install_with(&p("com.android.sys").version(5).build(), &[], |p| p.install_flags |= INSTALL_REQUEST_DOWNGRADE | INSTALL_ALLOW_DOWNGRADE);
    assert_eq!(r.return_code, INSTALL_FAILED_VERSION_DOWNGRADE);
    // uninstall the update
    e.host.clear();
    let d = e.pm.delete_package(Caller::system(), "com.android.sys", -1, USER_ALL, 0);
    assert_eq!(d.code, DELETE_SUCCEEDED);
    let pi = e.pm.get_package_info(Caller::system(), "com.android.sys", 0, 0).unwrap();
    assert_eq!(pi.version_code, 10);
    assert_eq!(pi.application_info.as_ref().unwrap().flags & FLAG_UPDATED_SYSTEM_APP, 0);
    assert_eq!(pi.application_info.unwrap().source_dir, sys_dir);
    assert!(!e.fs.exists(&data_dir), "update code removed");
    assert_eq!(e.host.broadcast_actions(), vec![ACTION_PACKAGE_REMOVED, ACTION_PACKAGE_ADDED, ACTION_PACKAGE_REPLACED, ACTION_MY_PACKAGE_REPLACED]);
    // now it is a plain system app again
    assert_eq!(e.pm.delete_package(Caller::system(), "com.android.sys", -1, USER_ALL, 0).code, DELETE_FAILED_INTERNAL_ERROR);
}

#[test]
fn clear_application_user_data_and_cache() {
    let mut e = TestEnv::new();
    e.boot();
    let r = e.must_install(&p("com.example.a").build());
    e.host.clear();
    assert!(e.pm.clear_application_user_data(Caller::system(), "com.example.a", 0).unwrap());
    let fx = e.host.effects();
    assert!(fx.iter().any(|f| matches!(f, Effect::ClearAppData { cache_only: false, .. })));
    assert!(e.host.broadcasts().iter().any(|b| b.action == ACTION_PACKAGE_DATA_CLEARED && b.int(EXTRA_UID) == Some(r.uid)));
    // the app itself may clear its data, strangers may not
    e.must_install(&p("com.example.b").build());
    assert!(e.pm.clear_application_user_data(Caller::new(r.uid), "com.example.a", 0).unwrap());
    let stranger = Caller::new(e.uid("com.example.b"));
    assert!(e.pm.clear_application_user_data(stranger, "com.example.a", 0).is_err());
    assert!(e.pm.delete_application_cache_files(Caller::new(r.uid), "com.example.a", 0).unwrap());
    assert!(e.host.effects().iter().any(|f| matches!(f, Effect::ClearAppData { cache_only: true, .. })));
}

#[test]
fn keep_uninstalled_packages_list_keeps_data() {
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p("com.example.a").build());
    e.pm.set_keep_uninstalled_packages(Caller::system(), &["com.example.a".to_string()]).unwrap();
    e.pm.delete_package(Caller::system(), "com.example.a", -1, USER_ALL, 0);
    assert!(e.pm.get_package_info(Caller::system(), "com.example.a", MATCH_UNINSTALLED_PACKAGES, 0).is_some());
}

#[test]
fn preferred_activities_of_a_removed_package_are_dropped() {
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&p("com.example.a").build());
    e.pm.add_preferred_activity(Caller::system(), IntentFilter::new().action("A").category(CATEGORY_DEFAULT), 0, vec![], ComponentName::new("com.example.a", "com.example.a.Main"), 0, false).unwrap();
    assert_eq!(e.pm.get_preferred_activities(None).len(), 1);
    e.pm.delete_package(Caller::system(), "com.example.a", -1, USER_ALL, 0);
    assert!(e.pm.get_preferred_activities(None).is_empty());
}
