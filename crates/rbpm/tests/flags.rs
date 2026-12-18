//! Flag semantics of the info queries (`PackageInfoUtils.generate*`, `PackageUserStateUtils.isMatch`).

use rbpm::consts::*;
use rbpm::host::*;
use rbpm::info::*;
use rbpm::intent::*;
use rbpm::model::*;
use rbpm::signing::*;
use rbpm::testing::*;
use rbpm::{Caller, Config, PmError};

const SYS: Caller = Caller { uid: 1000, pid: 0 };

fn rich() -> ParsedPackage {
    let mut b = PkgBuilder::new("com.rich")
        .version(42)
        .version_name("4.2")
        .launcher_activity("com.rich.Main")
        .activity("com.rich.Second", false, &[])
        .service("com.rich.Svc", true, &[])
        .receiver("com.rich.Rcv", true, &[])
        .provider("com.rich.Prov", "com.rich.auth", true)
        .uses_permission("android.permission.INTERNET")
        .uses_permission("android.permission.CAMERA")
        .permission("com.rich.PERM", 2)
        .instrumentation("com.rich.Instr", "com.rich")
        .uses_feature("android.hardware.camera", true)
        .app_meta("app.key", "app.value")
        .signed_by(b"CERT-RICH");
    b = b.tweak_component("com.rich.Second", |c| {
        c.meta_data.push(MetaData::new("act.key", "act.value"));
        c.label_res = 0x7f0a0001;
    });
    b.build()
}

fn env() -> TestEnv {
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&rich());
    e
}

fn pi(e: &TestEnv, flags: i64) -> PackageInfo {
    e.pm.get_package_info(SYS, "com.rich", flags, 0).unwrap()
}

#[test]
fn plain_package_info_has_no_optional_sections() {
    let e = env();
    let p = pi(&e, 0);
    assert!(p.activities.is_none() && p.services.is_none() && p.receivers.is_none() && p.providers.is_none());
    assert!(p.permissions.is_none() && p.requested_permissions.is_none());
    assert!(p.signatures.is_none() && p.signing_info.is_none() && p.gids.is_none() && p.instrumentation.is_none() && p.req_features.is_none());
    let a = p.application_info.unwrap();
    assert!(a.meta_data.is_none() && a.shared_library_files.is_none());
    assert_eq!((p.version_code, p.version_name.as_deref()), (42, Some("4.2")));
}

#[test]
fn component_sections() {
    let e = env();
    let p = pi(&e, GET_ACTIVITIES | GET_SERVICES | GET_RECEIVERS | GET_PROVIDERS | GET_INSTRUMENTATION);
    let names = |v: &Option<Vec<ActivityInfo>>| v.as_ref().unwrap().iter().map(|a| a.c.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&p.activities), vec!["com.rich.Main", "com.rich.Second"]);
    assert_eq!(names(&p.receivers), vec!["com.rich.Rcv"]);
    assert_eq!(p.services.unwrap()[0].c.name, "com.rich.Svc");
    let prov = p.providers.unwrap();
    assert_eq!((prov[0].c.name.as_str(), prov[0].authority.as_deref()), ("com.rich.Prov", Some("com.rich.auth")));
    let ins = p.instrumentation.unwrap();
    assert_eq!((ins[0].name.as_str(), ins[0].target_package.as_str()), ("com.rich.Instr", "com.rich"));
    // each component carries the application info
    assert_eq!(p.activities.unwrap()[0].c.application_info.package_name, "com.rich");
}

#[test]
fn meta_data_only_with_the_flag() {
    let e = env();
    let without = pi(&e, GET_ACTIVITIES);
    assert!(without.activities.unwrap()[1].c.meta_data.is_none());
    let with = pi(&e, GET_ACTIVITIES | GET_META_DATA);
    assert_eq!(with.activities.as_ref().unwrap()[1].c.meta_data.as_ref().unwrap()[0].name, "act.key");
    assert!(with.activities.unwrap()[0].c.meta_data.is_none(), "empty meta data is reported as null");
    assert_eq!(with.application_info.unwrap().meta_data.unwrap()[0], MetaData::new("app.key", "app.value"));
    let ai = e.pm.get_activity_info(SYS, &ComponentName::new("com.rich", "com.rich.Second"), GET_META_DATA, 0).unwrap();
    assert!(ai.c.meta_data.is_some());
    assert!(e.pm.get_activity_info(SYS, &ComponentName::new("com.rich", "com.rich.Second"), 0, 0).unwrap().c.meta_data.is_none());
}

#[test]
fn permissions_section_and_granted_marking() {
    let e = env();
    e.host.set_granted("com.rich", &["android.permission.INTERNET"]);
    let p = pi(&e, GET_PERMISSIONS);
    let perms = p.permissions.unwrap();
    assert_eq!((perms[0].name.as_str(), perms[0].protection_level), ("com.rich.PERM", 2));
    assert_ne!(perms[0].flags & (1 << 30), 0, "FLAG_INSTALLED");
    assert_eq!(p.requested_permissions.unwrap(), vec!["android.permission.INTERNET", "android.permission.CAMERA"]);
    let f = p.requested_permissions_flags.unwrap();
    assert_eq!(f[0], REQUESTED_PERMISSION_REQUIRED | REQUESTED_PERMISSION_GRANTED);
    assert_eq!(f[1], REQUESTED_PERMISSION_REQUIRED);
}

#[test]
fn signatures_and_signing_info() {
    let e = env();
    let p = pi(&e, GET_SIGNATURES);
    assert_eq!(p.signatures.unwrap(), vec![b"CERT-RICH".to_vec()]);
    assert!(p.signing_info.is_none());
    let p = pi(&e, GET_SIGNING_CERTIFICATES);
    assert_eq!(p.signing_info.unwrap().signatures, vec![b"CERT-RICH".to_vec()]);
    assert!(p.signatures.is_none());
    // with a lineage the deprecated signatures list reports the *oldest* certificate
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&PkgBuilder::new("com.rot").signing(SigningDetails::lineage(&[b"OLD", b"NEW"])).build());
    let p = e.pm.get_package_info(SYS, "com.rot", GET_SIGNATURES | GET_SIGNING_CERTIFICATES, 0).unwrap();
    assert_eq!(p.signatures.unwrap(), vec![b"OLD".to_vec()]);
    let si = p.signing_info.unwrap();
    assert_eq!(si.signatures, vec![b"NEW".to_vec()]);
    assert_eq!(si.past.len(), 2);
}

#[test]
fn gids_and_features_and_shared_library_flags() {
    let e = env();
    e.host.state.lock().unwrap().gids.insert(10000, vec![3003, 3004]);
    assert_eq!(pi(&e, GET_GIDS).gids, Some(vec![3003, 3004]));
    assert_eq!(e.pm.get_package_gids(SYS, "com.rich", 0, 0), Some(vec![3003, 3004]));
    assert_eq!(e.pm.get_package_gids(SYS, "com.nope", 0, 0), None);
    let p = pi(&e, GET_CONFIGURATIONS);
    assert_eq!(p.req_features.unwrap()[0].name.as_deref(), Some("android.hardware.camera"));
}

#[test]
fn disabled_components_and_match_flags() {
    let mut e = env();
    let second = ComponentName::new("com.rich", "com.rich.Second");
    e.pm.set_component_enabled_setting(SYS, &second, COMPONENT_ENABLED_STATE_DISABLED, DONT_KILL_APP, 0, None).unwrap();
    let names = |p: PackageInfo| p.activities.unwrap().iter().map(|a| a.c.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(pi(&e, GET_ACTIVITIES)), vec!["com.rich.Main"]);
    assert_eq!(names(pi(&e, GET_ACTIVITIES | MATCH_DISABLED_COMPONENTS)), vec!["com.rich.Main", "com.rich.Second"]);
    assert!(e.pm.get_activity_info(SYS, &second, 0, 0).is_none());
    assert!(e.pm.get_activity_info(SYS, &second, MATCH_DISABLED_COMPONENTS, 0).is_some());
    // the ActivityInfo of an enabled-in-manifest component says enabled=true: the *user* state is separate
    assert!(e.pm.get_activity_info(SYS, &second, MATCH_DISABLED_COMPONENTS, 0).unwrap().c.enabled);
    // application-level disabled: component queries fail, application info does not
    e.pm.set_application_enabled_setting(SYS, "com.rich", COMPONENT_ENABLED_STATE_DISABLED_USER, DONT_KILL_APP, 0, Some("com.shell")).unwrap();
    assert!(e.pm.get_activity_info(SYS, &ComponentName::new("com.rich", "com.rich.Main"), 0, 0).is_none());
    let ai = e.pm.get_application_info(SYS, "com.rich", 0, 0).unwrap();
    assert!(!ai.enabled);
    assert_eq!(ai.enabled_setting, COMPONENT_ENABLED_STATE_DISABLED_USER);
    assert!(pi(&e, GET_ACTIVITIES).activities.unwrap().is_empty());
    assert!(e.pm.get_activity_info(SYS, &ComponentName::new("com.rich", "com.rich.Main"), MATCH_DISABLED_COMPONENTS, 0).is_some());
    // DISABLED_UNTIL_USED: enabled in the info only with the until-used flag
    e.pm.set_application_enabled_setting(SYS, "com.rich", COMPONENT_ENABLED_STATE_DISABLED_UNTIL_USED, DONT_KILL_APP, 0, None).unwrap();
    assert!(!e.pm.get_application_info(SYS, "com.rich", 0, 0).unwrap().enabled);
    assert!(e.pm.get_application_info(SYS, "com.rich", MATCH_DISABLED_UNTIL_USED_COMPONENTS, 0).unwrap().enabled);
    assert!(e.pm.get_activity_info(SYS, &ComponentName::new("com.rich", "com.rich.Main"), MATCH_DISABLED_UNTIL_USED_COMPONENTS, 0).is_some());
    // explicitly ENABLED overrides a manifest-disabled application
    e.must_install(&PkgBuilder::new("com.off").app_enabled(false).launcher_activity("com.off.A").build());
    assert!(!e.pm.get_application_info(SYS, "com.off", 0, 0).unwrap().enabled);
    assert!(e.pm.get_activity_info(SYS, &ComponentName::new("com.off", "com.off.A"), 0, 0).is_none());
    e.pm.set_application_enabled_setting(SYS, "com.off", COMPONENT_ENABLED_STATE_ENABLED, DONT_KILL_APP, 0, None).unwrap();
    assert!(e.pm.get_application_info(SYS, "com.off", 0, 0).unwrap().enabled);
    assert!(e.pm.get_activity_info(SYS, &ComponentName::new("com.off", "com.off.A"), 0, 0).is_some());
}

#[test]
fn match_system_only_and_factory_only() {
    let mut e = TestEnv::new();
    e.put_system_app("/system/app", &PkgBuilder::new("com.sys.a").build());
    e.boot();
    e.must_install(&PkgBuilder::new("com.user.a").build());
    assert!(e.pm.get_package_info(SYS, "com.user.a", 0, 0).is_some());
    assert!(e.pm.get_application_info(SYS, "com.user.a", MATCH_SYSTEM_ONLY, 0).is_none());
    assert!(e.pm.get_application_info(SYS, "com.sys.a", MATCH_SYSTEM_ONLY, 0).is_some());
    // MATCH_FACTORY_ONLY: only packages of the system image
    assert!(e.pm.get_package_info(SYS, "com.user.a", MATCH_FACTORY_ONLY, 0).is_none());
    assert!(e.pm.get_package_info(SYS, "com.sys.a", MATCH_FACTORY_ONLY, 0).is_some());
    let l = e.pm.get_installed_packages(SYS, MATCH_FACTORY_ONLY, 0);
    assert_eq!(l.len(), 1);
    assert_eq!(l[0].package_name, "com.sys.a");
    // system packages: still reported by MATCH_UNINSTALLED_PACKAGES for a user that removed them
}

#[test]
fn hidden_suspended_and_stopped_state_show_in_flags() {
    let mut e = env();
    let ai = |e: &TestEnv, f: i64| e.pm.get_application_info(SYS, "com.rich", f, 0);
    assert!(e.pm.set_application_hidden_setting(SYS, "com.rich", true, 0).unwrap());
    assert!(!e.pm.set_application_hidden_setting(SYS, "com.rich", true, 0).unwrap(), "no change");
    assert!(ai(&e, 0).is_none(), "hidden packages disappear");
    assert!(!e.pm.is_package_available(SYS, "com.rich", 0));
    let a = ai(&e, MATCH_UNINSTALLED_PACKAGES).unwrap();
    assert_ne!(a.private_flags & PRIVATE_FLAG_HIDDEN, 0);
    assert!(e.pm.get_application_hidden_setting(SYS, "com.rich", 0).unwrap());
    assert!(e.pm.set_application_hidden_setting(Caller::new(10100), "com.rich", false, 0).is_err());
    e.pm.set_application_hidden_setting(SYS, "com.rich", false, 0).unwrap();
    assert!(ai(&e, 0).is_some());
    // suspended
    let failed = e.pm.set_packages_suspended(SYS, &["com.rich".to_string(), "com.nope".to_string(), "android".to_string()], true, Some("take a break"), "com.parent", 0).unwrap();
    assert_eq!(failed, vec!["com.nope", "android"]);
    assert_ne!(ai(&e, 0).unwrap().flags & FLAG_SUSPENDED, 0);
    assert!(e.pm.is_package_suspended_for_user(SYS, "com.rich", 0).unwrap());
    assert_eq!(e.pm.get_suspending_package(SYS, "com.rich", 0).as_deref(), Some("com.parent"));
    assert!(e.pm.check_package_startable(SYS, "com.rich", 0).is_err());
    let b = e.host.broadcasts().into_iter().rev().find(|b| b.action == ACTION_PACKAGES_SUSPENDED).unwrap();
    assert_eq!(b.extras.get(EXTRA_CHANGED_PACKAGE_LIST), Some(&Extra::StrList(vec!["com.rich".into()])));
    e.pm.set_packages_suspended(SYS, &["com.rich".to_string()], false, None, "com.parent", 0).unwrap();
    assert_eq!(ai(&e, 0).unwrap().flags & FLAG_SUSPENDED, 0);
    assert!(e.host.broadcast_actions().contains(&ACTION_PACKAGES_UNSUSPENDED.to_string()));
    assert!(e.pm.check_package_startable(SYS, "com.rich", 0).is_ok());
    // the suspender cannot suspend itself, and callers need SUSPEND_APPS
    assert_eq!(e.pm.set_packages_suspended(SYS, &["com.rich".to_string()], true, None, "com.rich", 0).unwrap(), vec!["com.rich"]);
    assert!(e.pm.set_packages_suspended(Caller::new(10100), &["com.rich".to_string()], true, None, "x.y", 0).is_err());
}

#[test]
fn stopped_state_and_first_launch() {
    let mut e = env();
    assert!(e.pm.is_package_stopped_for_user(SYS, "com.rich", 0).unwrap());
    e.host.clear();
    e.pm.set_package_stopped_state(SYS, "com.rich", false, 0).unwrap();
    assert!(!e.pm.is_package_stopped_for_user(SYS, "com.rich", 0).unwrap());
    let b = e.host.broadcasts();
    assert_eq!(b.len(), 1);
    assert_eq!(b[0].action, ACTION_PACKAGE_FIRST_LAUNCH);
    assert_eq!(b[0].data_package.as_deref(), Some("com.rich"));
    // stopping and starting again: no second first-launch broadcast
    e.host.clear();
    e.pm.set_package_stopped_state(SYS, "com.rich", true, 0).unwrap();
    e.pm.set_package_stopped_state(SYS, "com.rich", false, 0).unwrap();
    assert!(e.host.broadcasts().is_empty());
    let ai = e.pm.get_application_info(SYS, "com.rich", 0, 0).unwrap();
    assert_eq!(ai.flags & FLAG_STOPPED, 0);
    assert_eq!(ai.private_flags_ext & PRIVATE_FLAG_EXT_NOT_LAUNCHED, 0);
    // permission: the app itself or FORCE_STOP_PACKAGES
    assert!(e.pm.set_package_stopped_state(Caller::new(10200), "com.rich", true, 0).is_err());
}

#[test]
fn match_uninstalled_and_any_user() {
    let mut cfg = Config::default();
    cfg.users = vec![0, 10];
    let mut e = TestEnv::with_config(cfg);
    e.boot();
    e.install_with(&PkgBuilder::new("com.only0").build(), &[], |p| p.user_id = 0);
    assert!(e.pm.get_package_info(SYS, "com.only0", 0, 10).is_none());
    assert!(e.pm.get_package_info(SYS, "com.only0", MATCH_ANY_USER, 10).is_some(), "the package exists on the device");
    assert!(e.pm.get_installed_packages(SYS, 0, 10).iter().all(|p| p.package_name != "com.only0"));
    assert!(e.pm.get_installed_packages(SYS, MATCH_ANY_USER, 10).iter().any(|p| p.package_name == "com.only0"));
    // MATCH_UNINSTALLED_PACKAGES alone: user 10 has no data for it
    assert!(e.pm.get_package_info(SYS, "com.only0", MATCH_UNINSTALLED_PACKAGES, 10).is_none());
    // unknown users yield nothing
    assert!(e.pm.get_package_info(SYS, "com.only0", 0, 77).is_none());
    assert!(e.pm.get_installed_packages(SYS, 0, 77).is_empty());
}

#[test]
fn installed_packages_come_in_arraymap_hash_order() {
    let mut e = TestEnv::new();
    e.boot();
    for n in ["com.zeta.app", "com.alpha.app", "com.mid.app", "a.b", "org.example.x"] {
        e.must_install(&PkgBuilder::new(n).build());
    }
    let list: Vec<String> = e.pm.get_installed_packages(SYS, 0, 0).into_iter().map(|p| p.package_name).collect();
    let mut expected = list.clone();
    expected.sort_by_key(|n| rbpm::settings::java_string_hash(n));
    assert_eq!(list, expected, "`mPackages` is an ArrayMap sorted by String.hashCode()");
    assert_eq!(list.len(), 5);
    let apps: Vec<String> = e.pm.get_installed_applications(SYS, 0, 0).into_iter().map(|a| a.package_name).collect();
    assert_eq!(apps, list);
    assert_eq!(e.pm.get_all_packages(SYS), list);
}

#[test]
fn application_info_fields() {
    let mut e = TestEnv::new();
    e.boot();
    let mut b = PkgBuilder::new("com.fields").version(9).min_sdk(21).target_sdk(35).application_class("com.fields.App").debuggable().launcher_activity("com.fields.Main").build();
    b.application.label_res = 0x7f0b0001;
    b.application.icon = 0x7f0c0002;
    b.application.theme = 0x7f0d0003;
    b.application.process_name = "com.fields".into();
    e.must_install(&b);
    let a = e.pm.get_application_info(SYS, "com.fields", 0, 0).unwrap();
    assert_eq!((a.name.as_deref(), a.process_name.as_str()), (Some("com.fields.App"), "com.fields"));
    assert_eq!((a.target_sdk_version, a.min_sdk_version, a.version_code), (35, 21, 9));
    assert_eq!((a.label_res, a.icon, a.theme), (0x7f0b0001, 0x7f0c0002, 0x7f0d0003));
    assert_ne!(a.flags & FLAG_DEBUGGABLE, 0);
    assert_ne!(a.flags & FLAG_HAS_CODE, 0);
    assert_ne!(a.flags & FLAG_ALLOW_BACKUP, 0);
    assert_eq!(a.data_dir.as_deref(), Some("/data/user/0/com.fields"));
    assert_eq!(a.device_protected_data_dir.as_deref(), Some("/data/user_de/0/com.fields"));
    assert_eq!(a.credential_protected_data_dir.as_deref(), Some("/data/user/0/com.fields"));
    assert_eq!(a.se_info, "default:targetSdkVersion=35:complete");
    assert_eq!(a.task_affinity.as_deref(), Some("com.fields"));
    // default-to-device-protected storage
    let mut d = PkgBuilder::new("com.de").build();
    d.application.default_to_device_protected_storage = true;
    e.must_install(&d);
    let a = e.pm.get_application_info(SYS, "com.de", 0, 0).unwrap();
    assert_eq!(a.data_dir.as_deref(), Some("/data/user_de/0/com.de"));
    assert_ne!(a.private_flags & PRIVATE_FLAG_DEFAULT_TO_DEVICE_PROTECTED_STORAGE, 0);
    // a package uninstalled with DELETE_KEEP_DATA has no code: the stub ApplicationInfo has no paths
    e.pm.delete_package(SYS, "com.fields", -1, USER_ALL, DELETE_KEEP_DATA);
    let a = e.pm.get_application_info(SYS, "com.fields", MATCH_UNINSTALLED_PACKAGES, 0).unwrap();
    assert!(a.data_dir.is_none() && a.source_dir.is_empty());
    assert_eq!(a.flags & FLAG_INSTALLED, 0);
    assert_eq!(a.uid, 10000);
    assert_eq!(a.version_code, 9);
}

#[test]
fn component_info_inherits_defaults() {
    let mut e = TestEnv::new();
    e.boot();
    let mut b = PkgBuilder::new("com.defaults").launcher_activity("com.defaults.Main").build();
    b.application.process_name = "com.defaults:remote".into();
    b.application.task_affinity = Some("com.defaults.aff".into());
    e.must_install(&b);
    let a = e.pm.get_activity_info(SYS, &ComponentName::new("com.defaults", "com.defaults.Main"), 0, 0).unwrap();
    assert_eq!(a.c.process_name, "com.defaults:remote", "component without android:process uses the application's");
    assert_eq!(a.task_affinity.as_deref(), Some("com.defaults.aff"));
    assert!(a.c.exported);
}

#[test]
fn label_and_icon_overrides() {
    let mut e = env();
    let c = ComponentName::new("com.rich", "com.rich.Main");
    e.pm.override_label_and_icon(SYS, &c, Some("Renamed"), 0x7f0e0001, 0).unwrap();
    let a = e.pm.get_activity_info(SYS, &c, 0, 0).unwrap();
    assert_eq!((a.c.non_localized_label.as_deref(), a.c.icon), (Some("Renamed"), 0x7f0e0001));
    assert!(e.pm.override_label_and_icon(Caller::new(10300), &c, Some("x"), 0, 0).is_err());
    e.pm.restore_label_and_icon(SYS, &c, 0).unwrap();
    assert_eq!(e.pm.get_activity_info(SYS, &c, 0, 0).unwrap().c.non_localized_label, None);
}

#[test]
fn enabled_setting_api_rules_and_broadcasts() {
    let mut e = env();
    e.host.clear();
    let main = ComponentName::new("com.rich", "com.rich.Main");
    // default state
    assert_eq!(e.pm.get_component_enabled_setting(SYS, &main, 0).unwrap(), COMPONENT_ENABLED_STATE_DEFAULT);
    // disabling kills the app and broadcasts PACKAGE_CHANGED with the component list
    e.pm.set_component_enabled_setting(SYS, &main, COMPONENT_ENABLED_STATE_DISABLED, 0, 0, None).unwrap();
    let b = e.host.broadcasts();
    assert_eq!(b.len(), 1);
    assert_eq!(b[0].action, ACTION_PACKAGE_CHANGED);
    assert_eq!(b[0].extras.get(EXTRA_CHANGED_COMPONENT_NAME_LIST), Some(&Extra::StrList(vec!["com.rich.Main".into()])));
    assert!(!b[0].flag(EXTRA_DONT_KILL_APP));
    assert_eq!(e.host.kills().len(), 1);
    // same state again: nothing happens
    e.host.clear();
    e.pm.set_component_enabled_setting(SYS, &main, COMPONENT_ENABLED_STATE_DISABLED, 0, 0, None).unwrap();
    assert!(e.host.effects().is_empty());
    // DONT_KILL_APP
    e.pm.set_component_enabled_setting(SYS, &main, COMPONENT_ENABLED_STATE_DEFAULT, DONT_KILL_APP, 0, None).unwrap();
    assert!(e.host.kills().is_empty());
    assert!(e.host.broadcasts()[0].flag(EXTRA_DONT_KILL_APP));
    // invalid states and unknown components
    assert!(matches!(e.pm.set_component_enabled_setting(SYS, &main, 9, 0, 0, None), Err(PmError::IllegalArgument(_))));
    assert!(matches!(e.pm.set_component_enabled_setting(SYS, &main, COMPONENT_ENABLED_STATE_DISABLED_USER, 0, 0, None), Err(PmError::IllegalArgument(_))), "component state cannot be DISABLED_USER");
    let nope = ComponentName::new("com.rich", "com.rich.Nope");
    let err = e.pm.set_component_enabled_setting(SYS, &nope, COMPONENT_ENABLED_STATE_DISABLED, 0, 0, None).unwrap_err();
    assert_eq!(err, PmError::IllegalArgument("Component class com.rich.Nope does not exist in com.rich".into()));
    // the READ side does not look at the manifest (oracle: real Android 16 answers COMPONENT_ENABLED_STATE_DEFAULT for a class the package does not have)
    assert_eq!(e.pm.get_component_enabled_setting(SYS, &nope, 0), Ok(COMPONENT_ENABLED_STATE_DEFAULT));
    assert!(matches!(e.pm.get_component_enabled_setting(SYS, &ComponentName::new("com.nope", "x"), 0), Err(PmError::IllegalArgument(_))));
    assert!(matches!(e.pm.set_component_enabled_setting(SYS, &ComponentName::new("com.nope", "x"), COMPONENT_ENABLED_STATE_DISABLED, 0, 0, None), Err(PmError::IllegalArgument(_))));
    // permission: another app needs CHANGE_COMPONENT_ENABLED_STATE
    e.must_install(&PkgBuilder::new("com.other").query_all_packages().build());
    let other = Caller::new(e.uid("com.other"));
    assert!(matches!(e.pm.set_component_enabled_setting(other, &main, COMPONENT_ENABLED_STATE_DISABLED, 0, 0, None), Err(PmError::Security(_))));
    e.host.grant_uid_permission(other.uid, "android.permission.CHANGE_COMPONENT_ENABLED_STATE");
    e.pm.set_component_enabled_setting(other, &main, COMPONENT_ENABLED_STATE_DISABLED, 0, 0, None).unwrap();
    // the app itself may change its own components
    let own = Caller::new(e.uid("com.rich"));
    e.pm.set_component_enabled_setting(own, &main, COMPONENT_ENABLED_STATE_ENABLED, 0, 0, None).unwrap();
    assert_eq!(e.pm.get_component_enabled_setting(own, &main, 0).unwrap(), COMPONENT_ENABLED_STATE_ENABLED);
}

#[test]
fn batch_component_changes_send_one_broadcast_per_package() {
    let mut e = env();
    e.host.clear();
    let a = ComponentName::new("com.rich", "com.rich.Main");
    let b = ComponentName::new("com.rich", "com.rich.Second");
    e.pm.set_component_enabled_settings(SYS, &[(a, COMPONENT_ENABLED_STATE_DISABLED, DONT_KILL_APP), (b, COMPONENT_ENABLED_STATE_DISABLED, DONT_KILL_APP)], 0, None).unwrap();
    let bs = e.host.broadcasts();
    assert_eq!(bs.len(), 1);
    assert_eq!(bs[0].extras.get(EXTRA_CHANGED_COMPONENT_NAME_LIST), Some(&Extra::StrList(vec!["com.rich.Main".into(), "com.rich.Second".into()])));
    // an invalid entry fails the whole batch and changes nothing
    e.host.clear();
    let r = e.pm.set_component_enabled_settings(SYS, &[(ComponentName::new("com.rich", "com.rich.Svc"), COMPONENT_ENABLED_STATE_DISABLED, DONT_KILL_APP), (ComponentName::new("com.rich", "com.rich.Nope"), COMPONENT_ENABLED_STATE_DISABLED, DONT_KILL_APP)], 0, None);
    assert!(r.is_err());
    assert_eq!(e.pm.get_component_enabled_setting(SYS, &ComponentName::new("com.rich", "com.rich.Svc"), 0).unwrap(), COMPONENT_ENABLED_STATE_DEFAULT);
}

#[test]
fn application_enabled_setting_rules() {
    let mut e = env();
    e.host.clear();
    e.pm.set_application_enabled_setting(SYS, "com.rich", COMPONENT_ENABLED_STATE_DISABLED_USER, 0, 0, Some("com.settings")).unwrap();
    let b = e.host.broadcasts();
    assert_eq!(b[0].extras.get(EXTRA_CHANGED_COMPONENT_NAME_LIST), Some(&Extra::StrList(vec!["com.rich".into()])), "package-level changes list the package name");
    assert_eq!(e.pm.get_application_enabled_setting(SYS, "com.rich", 0).unwrap(), COMPONENT_ENABLED_STATE_DISABLED_USER);
    assert!(e.pm.settings().packages["com.rich"].users[&0].last_disable_app_caller.as_deref() == Some("com.settings"));
    e.pm.set_application_enabled_setting(SYS, "com.rich", COMPONENT_ENABLED_STATE_DEFAULT, DONT_KILL_APP, 0, None).unwrap();
    assert!(e.pm.settings().packages["com.rich"].users[&0].last_disable_app_caller.is_none());
    assert!(matches!(e.pm.set_application_enabled_setting(SYS, "com.nope", COMPONENT_ENABLED_STATE_DISABLED, 0, 0, None), Err(PmError::IllegalArgument(_))));
    assert!(matches!(e.pm.set_application_enabled_setting(SYS, "com.rich", 77, 0, 0, None), Err(PmError::IllegalArgument(_))));
    assert!(matches!(e.pm.get_application_enabled_setting(SYS, "com.nope", 0), Err(PmError::IllegalArgument(_))));
}

#[test]
fn enabled_state_survives_reboot() {
    let mut e = env();
    let c = ComponentName::new("com.rich", "com.rich.Second");
    e.pm.set_component_enabled_setting(SYS, &c, COMPONENT_ENABLED_STATE_DISABLED, DONT_KILL_APP, 0, None).unwrap();
    e.pm.set_application_enabled_setting(SYS, "com.rich", COMPONENT_ENABLED_STATE_DISABLED_UNTIL_USED, DONT_KILL_APP, 0, None).unwrap();
    e.reboot();
    e.boot();
    assert_eq!(e.pm.get_component_enabled_setting(SYS, &c, 0).unwrap(), COMPONENT_ENABLED_STATE_DISABLED);
    assert_eq!(e.pm.get_application_enabled_setting(SYS, "com.rich", 0).unwrap(), COMPONENT_ENABLED_STATE_DISABLED_UNTIL_USED);
}

#[test]
fn feature_queries() {
    let e = env();
    e.host.set_features(&[("android.hardware.camera", 0), ("android.software.webview", 1)]);
    assert!(e.pm.has_system_feature("android.hardware.camera", 0));
    assert!(e.pm.has_system_feature("android.software.webview", 1));
    assert!(!e.pm.has_system_feature("android.software.webview", 2), "version must be at least the requested one");
    assert!(!e.pm.has_system_feature("android.hardware.nfc", 0));
    let all = e.pm.get_system_available_features();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].name.as_deref(), Some("android.hardware.camera"));
}

/// Google Play services sorts the features into a `TreeSet` with `name == null ? (other == null ? 0 : -1) : name.compareTo(other.name)`: the nameless
/// GL ES entry must come LAST (as `PackageManagerService` appends it), else the first named feature inserted after it throws `NullPointerException: rhs == null`.
#[test]
fn the_nameless_gl_es_feature_is_last() {
    let e = env();
    e.host.set_features_with_gl_entry_first(&[("android.software.webview", 1), ("android.hardware.camera", 0)], 0x30002);
    let all = e.pm.get_system_available_features();
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].name.as_deref(), Some("android.hardware.camera"));
    assert_eq!(all[1].name.as_deref(), Some("android.software.webview"));
    assert_eq!(all[2].name, None);
    assert_eq!(all[2].gl_es_version, 0x30002);
}

#[test]
fn uid_and_name_queries() {
    let mut e = TestEnv::new();
    e.put_system_app("/system/priv-app", &PkgBuilder::new("com.android.settings").shared_user("android.uid.system").build());
    e.boot();
    let a = e.must_install(&PkgBuilder::new("com.a").build());
    let c = SYS;
    assert_eq!(e.pm.get_package_uid(c, "com.a", 0, 0), a.uid);
    assert_eq!(e.pm.get_package_uid(c, "com.nope", 0, 0), -1);
    assert_eq!(e.pm.get_name_for_uid(c, a.uid).as_deref(), Some("com.a"));
    assert_eq!(e.pm.get_name_for_uid(c, a.uid + 1), None);
    assert_eq!(e.pm.get_name_for_uid(c, 1000).as_deref(), Some("shared:android.uid.system"));
    assert_eq!(e.pm.get_names_for_uids(c, &[a.uid, 1000, 424242]), vec![Some("com.a".into()), Some("shared:android.uid.system".into()), None]);
    assert_eq!(e.pm.get_packages_for_uid(c, a.uid).unwrap(), vec!["com.a"]);
    assert!(e.pm.get_packages_for_uid(c, 424242).is_none());
    // another user's uid of the same app
    assert_eq!(e.pm.get_name_for_uid(c, make_uid(10, a.uid)).as_deref(), Some("com.a"));
    assert_eq!(e.pm.get_flags_for_uid(1000) as u32 & FLAG_SYSTEM, FLAG_SYSTEM);
    assert!(e.pm.is_uid_privileged(1000));
    assert!(!e.pm.is_uid_privileged(a.uid));
    assert_eq!(e.pm.get_flags_for_uid(a.uid) as u32 & FLAG_SYSTEM, 0);
    assert_eq!(e.pm.get_private_flags_for_uid(1000) as u32 & PRIVATE_FLAG_PRIVILEGED, PRIVATE_FLAG_PRIVILEGED);
}

#[test]
fn check_signatures_matrix() {
    let mut e = TestEnv::new();
    e.boot();
    e.must_install(&PkgBuilder::new("com.a1").signed_by(b"A").query_all_packages().build());
    e.must_install(&PkgBuilder::new("com.a2").signed_by(b"A").build());
    e.must_install(&PkgBuilder::new("com.b1").signed_by(b"B").build());
    e.must_install(&PkgBuilder::new("com.ab").signing(SigningDetails::multi(&[b"A", b"B"])).build());
    let me = Caller::new(e.uid("com.a1"));
    let cs = |a: &str, b: &str| e.pm.check_signatures(me, a, b, 0);
    assert_eq!(cs("com.a1", "com.a2"), SIGNATURE_MATCH);
    assert_eq!(cs("com.a1", "com.b1"), SIGNATURE_NO_MATCH);
    assert_eq!(cs("com.a1", "com.ab"), SIGNATURE_NO_MATCH);
    assert_eq!(cs("com.ab", "com.ab"), SIGNATURE_MATCH);
    assert_eq!(cs("com.a1", "com.nope"), SIGNATURE_UNKNOWN_PACKAGE);
    assert_eq!(cs("com.nope", "com.a1"), SIGNATURE_UNKNOWN_PACKAGE);
    assert_eq!(e.pm.check_uid_signatures(me, e.uid("com.a1"), e.uid("com.a2")), SIGNATURE_MATCH);
    assert_eq!(e.pm.check_uid_signatures(me, e.uid("com.a1"), e.uid("com.b1")), SIGNATURE_NO_MATCH);
    assert_eq!(e.pm.check_uid_signatures(me, e.uid("com.a1"), 424242), SIGNATURE_UNKNOWN_PACKAGE);
    assert!(e.pm.has_signing_certificate(me, "com.a2", b"A", 0));
    assert!(!e.pm.has_signing_certificate(me, "com.a2", b"B", 0));
    assert!(e.pm.has_uid_signing_certificate(me, e.uid("com.b1"), b"B", 0));
    // a lineage: either cert of the lineage counts
    e.must_install(&PkgBuilder::new("com.rot").signing(SigningDetails::lineage(&[b"OLD", b"NEW"])).build());
    assert!(e.pm.has_signing_certificate(me, "com.rot", b"OLD", 0));
    assert!(e.pm.has_signing_certificate(me, "com.rot", b"NEW", 0));
    // unsigned vs signed
    assert_eq!(rbpm::query::compare_signatures(&SigningDetails::unknown(), &SigningDetails::single(b"A")), SIGNATURE_FIRST_NOT_SIGNED);
    assert_eq!(rbpm::query::compare_signatures(&SigningDetails::single(b"A"), &SigningDetails::unknown()), SIGNATURE_SECOND_NOT_SIGNED);
    assert_eq!(rbpm::query::compare_signatures(&SigningDetails::unknown(), &SigningDetails::unknown()), SIGNATURE_NEITHER_SIGNED);
}

#[test]
fn shared_libraries_queries() {
    let mut cfg = Config::default();
    cfg.builtin_libraries = vec![("org.apache.http.legacy".into(), "/system/framework/org.apache.http.legacy.jar".into()), ("android.test.base".into(), "/system/framework/android.test.base.jar".into())];
    let mut e = TestEnv::with_config(cfg);
    e.boot();
    e.must_install(&PkgBuilder::new("com.lib").declares_library("org.dyn", LIB_DYNAMIC, -1).declares_library("org.sdk", LIB_SDK, 2).build());
    e.must_install(&PkgBuilder::new("com.user").uses_library("org.apache.http.legacy", true).uses_library("org.dyn", true).build());
    assert_eq!(e.pm.get_system_shared_library_names(), vec!["android.test.base", "org.apache.http.legacy"]);
    assert_eq!(e.pm.get_system_shared_library_names_and_paths().len(), 2);
    let libs = e.pm.get_shared_libraries(SYS, "com.user", 0, 0);
    let mut n: Vec<_> = libs.iter().map(|l| (l.name.clone(), l.type_)).collect();
    n.sort();
    assert_eq!(n, vec![("org.apache.http.legacy".to_string(), SHARED_LIB_BUILTIN), ("org.dyn".to_string(), SHARED_LIB_DYNAMIC)]);
    let dec = e.pm.get_declared_shared_libraries(SYS, "com.lib", 0, 0).unwrap();
    let mut n: Vec<_> = dec.iter().map(|l| (l.name.clone(), l.type_, l.version)).collect();
    n.sort();
    assert_eq!(n, vec![("org.dyn".to_string(), SHARED_LIB_DYNAMIC, -1), ("org.sdk".to_string(), SHARED_LIB_SDK, 2)]);
    assert_eq!(dec[0].dependent_packages.len() + dec[1].dependent_packages.len(), 1);
    assert!(e.pm.get_declared_shared_libraries(Caller::new(10100), "com.lib", 0, 0).is_err());
}

#[test]
fn changed_packages_tracking() {
    let mut e = TestEnv::new();
    e.boot();
    assert!(e.pm.get_changed_packages(SYS, 0, 0).is_none());
    let seq0 = 1;
    e.must_install(&PkgBuilder::new("com.a").build());
    e.must_install(&PkgBuilder::new("com.b").build());
    let c = e.pm.get_changed_packages(SYS, seq0, 0).unwrap();
    assert_eq!(c.package_names, vec!["com.a", "com.b"]);
    assert!(e.pm.get_changed_packages(SYS, c.sequence_number, 0).is_none(), "nothing changed since");
    e.must_install(&PkgBuilder::new("com.a").version(2).build());
    let c2 = e.pm.get_changed_packages(SYS, c.sequence_number, 0).unwrap();
    assert_eq!(c2.package_names, vec!["com.a"]);
}

#[test]
fn query_instrumentation_and_persistent_apps() {
    let mut e = TestEnv::new();
    e.put_system_app("/system/app", &PkgBuilder::new("com.sys.persist").persistent().build());
    e.boot();
    e.must_install(&rich());
    let l = e.pm.query_instrumentation(SYS, Some("com.rich"), 0, 0);
    assert_eq!(l.len(), 1);
    assert!(e.pm.query_instrumentation(SYS, Some("com.other"), 0, 0).is_empty());
    assert_eq!(e.pm.query_instrumentation(SYS, None, 0, 0).len(), 1);
    assert!(e.pm.get_instrumentation_info(SYS, &ComponentName::new("com.rich", "com.rich.Instr"), 0, 0).is_some());
    let p = e.pm.get_persistent_applications(SYS, 0);
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].package_name, "com.sys.persist");
}

#[test]
fn query_content_providers_by_process_and_uid() {
    let mut e = TestEnv::new();
    e.boot();
    let mut a = PkgBuilder::new("com.a").provider("com.a.P1", "a1", true).provider("com.a.P2", "a2", true).build();
    a.providers[0].init_order = 1;
    a.providers[1].init_order = 5;
    a.providers[1].c.process_name = Some("com.a:remote".into());
    e.must_install(&a);
    e.must_install(&PkgBuilder::new("com.b").provider("com.b.P", "b", true).build());
    let all = e.pm.query_content_providers(SYS, None, -1, 0, None);
    assert_eq!(all.len(), 3);
    let main = e.pm.query_content_providers(SYS, Some("com.a"), -1, 0, None);
    assert_eq!(main.iter().map(|p| p.c.name.clone()).collect::<Vec<_>>(), vec!["com.a.P1"]);
    let by_uid = e.pm.query_content_providers(SYS, None, e.uid("com.a"), 0, None);
    assert_eq!(by_uid.iter().map(|p| p.c.name.clone()).collect::<Vec<_>>(), vec!["com.a.P2", "com.a.P1"], "higher initOrder first");
}

#[test]
fn protected_broadcasts_come_from_system_packages() {
    let mut e = TestEnv::new();
    e.put_system_app("/system/app", &PkgBuilder::new("com.sys.pb").protected_broadcast("com.sys.PROTECTED").build());
    e.boot();
    e.must_install(&PkgBuilder::new("com.third.pb").protected_broadcast("com.third.PROTECTED").build());
    assert!(e.pm.is_protected_broadcast("com.sys.PROTECTED"));
    assert!(!e.pm.is_protected_broadcast("com.third.PROTECTED"));
    assert!(e.pm.is_protected_broadcast(ACTION_PACKAGE_ADDED));
}

#[test]
fn packages_holding_permissions() {
    let e = env();
    e.host.set_granted("com.rich", &["android.permission.CAMERA"]);
    let l = e.pm.get_packages_holding_permissions(SYS, &["android.permission.CAMERA".to_string()], 0, 0);
    assert_eq!(l.len(), 1);
    assert!(e.pm.get_packages_holding_permissions(SYS, &["android.permission.RECORD_AUDIO".to_string()], 0, 0).is_empty());
    e.host.set_granted("com.rich", &[]);
    assert!(e.pm.get_packages_holding_permissions(SYS, &["android.permission.CAMERA".to_string()], 0, 0).is_empty());
}

#[test]
fn target_sdk_and_misc() {
    let e = env();
    assert_eq!(e.pm.get_target_sdk_version(SYS, "com.rich"), 36);
    assert_eq!(e.pm.get_target_sdk_version(SYS, "com.nope"), -1);
    assert!(e.pm.is_package_available(SYS, "com.rich", 0));
    assert!(!e.pm.is_package_available(SYS, "com.nope", 0));
    assert!(e.pm.check_package_startable(SYS, "com.rich", 0).is_ok());
    assert!(e.pm.check_package_startable(SYS, "com.nope", 0).is_err());
}

#[test]
fn generation_changes_with_the_component_roster_only() {
    // the activity manager caches an index of every manifest receiver and rebuilds it when this changes (docs/SYSTEM.md F70)
    let mut e = env();
    let g0 = e.pm.generation();
    // a first launch (stopped state), an installer name: who-sees-whom / bookkeeping, not the roster
    e.pm.set_package_stopped_state(SYS, "com.rich", false, 0).unwrap();
    assert_eq!(e.pm.generation(), g0, "the stopped state does not change what receivers exist");
    // a component enabled setting does
    let cn = ComponentName::new("com.rich", "com.rich.Rcv");
    e.pm.set_component_enabled_settings(SYS, &[(cn, COMPONENT_ENABLED_STATE_DISABLED, 0)], 0, None).unwrap();
    let g1 = e.pm.generation();
    assert!(g1 > g0, "disabling a receiver changes the roster");
    // so does a (re)install
    e.must_install(&rich());
    assert!(e.pm.generation() > g1, "a replace changes the roster");
}
