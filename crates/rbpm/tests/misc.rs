//! The smaller IPackageManager methods and caller checks.

use rbpm::consts::*;
use rbpm::testing::*;
use rbpm::{Caller, Config, PmError};

const SYS: Caller = Caller { uid: 1000, pid: 0 };

fn p(name: &str) -> PkgBuilder {
    PkgBuilder::new(name).launcher_activity(&format!("{name}.Main"))
}

#[test]
fn set_installer_package_name_rules() {
    let mut e = TestEnv::new();
    e.boot();
    let store = e.must_install(&p("com.store").query_all_packages().build());
    let other = e.must_install(&p("com.other").build());
    let app = e.must_install(&p("com.app").query_all_packages().build());
    // the system can set it
    e.pm.set_installer_package_name(SYS, "com.app", Some("com.store")).unwrap();
    assert_eq!(e.pm.get_installer_package_name(SYS, "com.app").unwrap().as_deref(), Some("com.store"));
    // only the current installer (or INSTALL_PACKAGES) can change it
    // (`other` cannot even see com.app: it is "unknown" to it)
    assert!(matches!(e.pm.set_installer_package_name(Caller::new(other.uid), "com.app", Some("com.other")), Err(PmError::IllegalArgument(_))));
    // a caller that sees everything but is not the installer of record is refused
    let seer = e.must_install(&p("com.seer").query_all_packages().build());
    assert!(matches!(e.pm.set_installer_package_name(Caller::new(seer.uid), "com.app", Some("com.other")), Err(PmError::Security(_))));

    e.pm.set_installer_package_name(Caller::new(store.uid), "com.app", Some("com.other")).unwrap();
    // an app without an installer may claim itself... through a package of its own uid
    e.pm.set_installer_package_name(SYS, "com.app", None).unwrap();
    assert!(e.pm.get_installer_package_name(SYS, "com.app").unwrap().is_none());
    e.pm.set_installer_package_name(Caller::new(app.uid), "com.app", Some("com.app")).unwrap();
    assert_eq!(e.pm.get_installer_package_name(SYS, "com.app").unwrap().as_deref(), Some("com.app"));
    e.pm.set_installer_package_name(SYS, "com.app", None).unwrap();
    // unknown packages
    assert!(matches!(e.pm.set_installer_package_name(SYS, "com.nope", None), Err(PmError::IllegalArgument(_))));
    assert!(matches!(e.pm.set_installer_package_name(SYS, "com.app", Some("com.nope")), Err(PmError::IllegalArgument(_))));
    assert!(matches!(e.pm.get_installer_package_name(SYS, "com.nope"), Err(PmError::IllegalArgument(_))));
}

#[test]
fn can_request_package_installs() {
    let mut e = TestEnv::new();
    e.boot();
    let a = e.must_install(&p("com.a").uses_permission("android.permission.REQUEST_INSTALL_PACKAGES").build());
    let b = e.must_install(&p("com.b").build());
    assert_eq!(e.pm.can_request_package_installs(Caller::new(a.uid), "com.a", 0).unwrap(), true);
    // without the manifest permission: SecurityException
    assert!(matches!(e.pm.can_request_package_installs(Caller::new(b.uid), "com.b", 0), Err(PmError::Security(_))));
    // only about yourself
    assert!(matches!(e.pm.can_request_package_installs(Caller::new(b.uid), "com.a", 0), Err(_)));
    assert_eq!(e.pm.can_request_package_installs(SYS, "com.a", 0).unwrap(), true);
}

#[test]
fn per_package_user_preferences() {
    let mut e = TestEnv::new();
    e.boot();
    let a = e.must_install(&p("com.a").build());
    let me = Caller::new(a.uid);
    assert_eq!(e.pm.get_splash_screen_theme(me, "com.a", 0), None);
    e.pm.set_splash_screen_theme(me, "com.a", Some("Theme.Splash"), 0).unwrap();
    assert_eq!(e.pm.get_splash_screen_theme(me, "com.a", 0).as_deref(), Some("Theme.Splash"));
    e.must_install(&p("com.b").build());
    assert!(e.pm.set_splash_screen_theme(Caller::new(e.uid("com.b")), "com.a", Some("x"), 0).is_err());
    assert_eq!(e.pm.get_user_min_aspect_ratio(SYS, "com.a", 0), 0);
    e.pm.set_user_min_aspect_ratio(SYS, "com.a", 0, 3).unwrap();
    assert_eq!(e.pm.get_user_min_aspect_ratio(SYS, "com.a", 0), 3);
    assert!(e.pm.set_user_min_aspect_ratio(me, "com.a", 0, 3).is_err());
    e.pm.set_harmful_app_warning(SYS, "com.a", Some("bad"), 0).unwrap();
    assert_eq!(e.pm.get_harmful_app_warning(SYS, "com.a", 0).unwrap().as_deref(), Some("bad"));
    assert!(e.pm.get_harmful_app_warning(me, "com.a", 0).is_err());
    // persisted
    e.reboot();
    e.boot();
    assert_eq!(e.pm.get_splash_screen_theme(SYS, "com.a", 0).as_deref(), Some("Theme.Splash"));
    assert_eq!(e.pm.get_user_min_aspect_ratio(SYS, "com.a", 0), 3);
}

#[test]
fn install_location_and_runtime_permission_version() {
    let mut e = TestEnv::new();
    e.boot();
    assert_eq!(e.pm.get_install_location(), INSTALL_LOCATION_AUTO);
    assert!(e.pm.set_install_location(SYS, INSTALL_LOCATION_INTERNAL_ONLY).unwrap());
    assert!(!e.pm.set_install_location(SYS, 77).unwrap());
    assert!(e.pm.set_install_location(Caller::new(10100), INSTALL_LOCATION_AUTO).is_err());
    assert_eq!(e.pm.get_runtime_permissions_version(0), 0);
    e.pm.set_runtime_permissions_version(SYS, 9, 0).unwrap();
    e.reboot();
    e.boot();
    assert_eq!(e.pm.get_install_location(), INSTALL_LOCATION_INTERNAL_ONLY);
    assert_eq!(e.pm.get_runtime_permissions_version(0), 9);
}

#[test]
fn well_known_packages() {
    let mut cfg = Config::default();
    cfg.well_known_packages.insert("permission_controller".into(), "com.android.permissioncontroller".into());
    cfg.well_known_packages.insert("setup_wizard".into(), "com.missing".into());
    let mut e = TestEnv::with_config(cfg);
    e.put_system_app("/system/priv-app", &p("com.android.permissioncontroller").build());
    e.boot();
    assert_eq!(e.pm.well_known_package("permission_controller").as_deref(), Some("com.android.permissioncontroller"));
    assert_eq!(e.pm.well_known_package("setup_wizard"), None, "not installed");
    assert_eq!(e.pm.well_known_package("nothing"), None);
}

#[test]
fn hidden_until_installed_system_apps() {
    let mut cfg = Config::default();
    cfg.users = vec![0, 10];
    let mut e = TestEnv::with_config(cfg);
    e.put_system_app("/system/app", &p("com.sys.optional").build());
    e.boot();
    e.pm.set_system_app_hidden_until_installed(SYS, "com.sys.optional", true).unwrap();
    // uninstall for user 10: hidden-until-installed packages stay hidden from normal queries ...
    e.pm.delete_package(SYS, "com.sys.optional", -1, 10, DELETE_SYSTEM_APP);
    assert!(e.pm.get_package_info(SYS, "com.sys.optional", MATCH_UNINSTALLED_PACKAGES, 10).is_none(), "hidden until installed");
    assert!(e.pm.get_package_info(SYS, "com.sys.optional", MATCH_UNINSTALLED_PACKAGES | MATCH_HIDDEN_UNTIL_INSTALLED_COMPONENTS, 10).is_some());
    // ... and installExistingPackage reveals it
    assert_eq!(e.pm.install_existing_package(SYS, "com.sys.optional", 10, 0, INSTALL_REASON_USER), INSTALL_SUCCEEDED);
    assert!(e.pm.get_package_info(SYS, "com.sys.optional", 0, 10).is_some());
    assert!(e.pm.set_system_app_hidden_until_installed(SYS, "com.nope", true).is_err());
}

#[test]
fn update_available_and_all_intent_filters() {
    let mut e = TestEnv::new();
    e.boot();
    let r = e.install_with(&p("com.a").build(), &[], |p| p.installer_package_name = Some("com.store".into()));
    assert!(r.ok());
    e.must_install(&p("com.store").build());
    let store = Caller::new(e.uid("com.store"));
    // "com.store" is the installer of record by name
    e.pm.set_update_available(store, "com.a", true).unwrap();
    assert!(e.pm.settings().packages["com.a"].update_available);
    assert!(e.pm.set_update_available(Caller::new(10999), "com.a", false).is_err());
    assert_eq!(e.pm.get_all_intent_filters(SYS, "com.a").len(), 1);
    assert_eq!(e.pm.get_intent_verification_status("com.a", 0), 0);
    assert!(!e.pm.is_instant_app(SYS, "com.a", 0));
    assert!(e.pm.get_instant_apps(SYS, 0).is_empty());
    // a reinstall clears the flag
    e.must_install(&p("com.a").version(2).build());
    assert!(!e.pm.settings().packages["com.a"].update_available);
}

#[test]
fn adding_a_user_installs_system_apps_only() {
    let mut e = TestEnv::new();
    e.put_system_app("/system/app", &p("com.sys.a").build());
    e.boot();
    e.must_install(&p("com.user.a").build());
    e.pm.on_user_added(11);
    assert!(e.pm.get_package_info(SYS, "com.sys.a", 0, 11).is_some());
    assert!(e.pm.get_package_info(SYS, "com.user.a", 0, 11).is_none());
    assert!(e.pm.get_package_info(SYS, "com.user.a", 0, 0).is_some());
}

#[test]
fn caller_helpers() {
    let c = Caller::new(1_010_005);
    assert_eq!((c.user_id(), c.app_id()), (10, 10005));
    assert!(Caller::system().is_system_or_root() && Caller::root().is_system_or_root());
    assert!(!Caller::shell().is_system_or_root() && Caller::shell().is_system_or_root_or_shell());
    assert_eq!(make_uid(10, 10005), 1_010_005);
    assert!(is_app(1_010_005) && !is_app(1000));
}

#[test]
fn package_manager_can_live_behind_a_mutex() {
    fn is_send<T: Send>() {}
    is_send::<rbpm::PackageManager>();
    let mut e = TestEnv::new();
    e.boot();
    let pm = std::sync::Mutex::new(e.pm);
    assert!(pm.lock().unwrap().get_all_packages(SYS).is_empty());
}
