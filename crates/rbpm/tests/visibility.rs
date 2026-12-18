//! Package visibility (`AppsFilterImpl`): who may see whom, and that every query applies it.

use rbpm::consts::*;
use rbpm::intent::*;
use rbpm::model::*;
use rbpm::testing::*;
use rbpm::{Caller, Config};

fn base(name: &str) -> PkgBuilder {
    PkgBuilder::new(name).launcher_activity(&format!("{name}.Main"))
}

/// A target with an exported VIEW https activity, a private activity, an exported service, a provider.
fn target() -> ParsedPackage {
    base("com.t.target")
        .activity("com.t.target.Web", true, &[IntentFilter::new().action(ACTION_VIEW).category(CATEGORY_DEFAULT).category(CATEGORY_BROWSABLE).scheme("https").authority("t.example.com", None)])
        .activity("com.t.target.Private", false, &[IntentFilter::new().action("com.t.PRIVATE")])
        .service("com.t.target.Svc", true, &[IntentFilter::new().action("com.t.SERVICE")])
        .provider("com.t.target.Prov", "com.t.authority", true)
        .provider("com.t.target.PrivProv", "com.t.private.authority", false)
        .receiver("com.t.target.Rcv", true, &[IntentFilter::new().action("android.intent.action.PACKAGE_ADDED")])
        .build()
}

struct World {
    e: TestEnv,
}

impl World {
    fn new() -> World {
        let mut e = TestEnv::new();
        e.boot();
        e.must_install(&target());
        World { e }
    }
    fn app(&mut self, b: PkgBuilder) -> Caller {
        let pkg = b.build();
        let r = self.e.must_install(&pkg);
        Caller::new(r.uid)
    }
    fn sees(&self, c: Caller, pkg: &str) -> bool {
        self.e.pm.get_package_info(c, pkg, 0, 0).is_some()
    }
}

#[test]
fn an_app_targeting_36_sees_nothing_by_default() {
    let mut w = World::new();
    let c = w.app(base("com.t.caller"));
    assert!(!w.sees(c, "com.t.target"));
    assert!(w.sees(c, "com.t.caller"), "it always sees itself");
    assert!(w.e.pm.get_application_info(c, "com.t.target", 0, 0).is_none());
    assert_eq!(w.e.pm.get_package_uid(c, "com.t.target", 0, 0), -1);
    assert!(w.e.pm.get_installed_packages(c, 0, 0).iter().all(|p| p.package_name != "com.t.target"));
    assert!(w.e.pm.get_installed_applications(c, 0, 0).iter().all(|p| p.package_name != "com.t.target"));
    let uid = w.e.uid("com.t.target");
    assert!(w.e.pm.get_packages_for_uid(c, uid).is_none());
    assert!(w.e.pm.get_name_for_uid(c, uid).is_none());
    assert_eq!(w.e.pm.check_signatures(c, "com.t.caller", "com.t.target", 0), SIGNATURE_UNKNOWN_PACKAGE);
    assert_eq!(w.e.pm.check_uid_signatures(c, c.uid, uid), SIGNATURE_UNKNOWN_PACKAGE);
    assert!(w.e.pm.get_activity_info(c, &ComponentName::new("com.t.target", "com.t.target.Web"), 0, 0).is_none());
    assert!(w.e.pm.get_provider_info(c, &ComponentName::new("com.t.target", "com.t.target.Prov"), 0, 0).is_none());
    assert!(w.e.pm.resolve_content_provider(c, "com.t.authority", 0, 0).is_none());
    assert!(w.e.pm.get_install_source_info(c, "com.t.target", 0).is_none());
    assert!(w.e.pm.get_application_enabled_setting(c, "com.t.target", 0).is_err());
    assert_eq!(w.e.pm.get_install_reason(c, "com.t.target", 0), INSTALL_REASON_UNKNOWN);
    // and the caller's own package still lists
    assert!(w.e.pm.get_installed_packages(c, 0, 0).iter().any(|p| p.package_name == "com.t.caller"));
}

#[test]
fn legacy_targets_and_privileged_callers_see_everything() {
    let mut w = World::new();
    let old = w.app(base("com.t.old").target_sdk(29));
    assert!(w.sees(old, "com.t.target"), "targetSdk < 30: filtering does not apply");
    for c in [Caller::system(), Caller::shell(), Caller::root(), Caller::new(1001), Caller::new(1000)] {
        assert!(w.sees(c, "com.t.target"), "{c:?}");
    }
    let all = w.app(base("com.t.all").query_all_packages());
    assert!(w.sees(all, "com.t.target"));
}

#[test]
fn an_isolated_process_is_judged_as_its_owner_app() {
    // the WebView renderer (uid 99xxx) asks for the provider package: it sees what the app it belongs to sees (`mIsolatedOwners`)
    let mut w = World::new();
    let owner = w.app(base("com.t.owner").queries_package("com.t.target"));
    let plain = w.app(base("com.t.plain"));
    let iso = Caller::new(99001);
    assert!(!w.sees(iso, "com.t.target"), "an unregistered isolated uid sees nothing");
    w.e.pm.add_isolated_uid(99001, owner.uid);
    assert!(w.sees(iso, "com.t.target"), "the owner declares <queries> for it");
    assert!(w.sees(iso, "com.t.owner"), "and it is its owner's own package");
    assert!(!w.sees(iso, "com.t.plain"));
    w.e.pm.add_isolated_uid(99001, plain.uid);
    assert!(!w.sees(iso, "com.t.target"), "the uid was reused by another app");
    w.e.pm.remove_isolated_uid(99001);
    assert!(!w.sees(iso, "com.t.plain"));
}

#[test]
fn queries_package() {
    let mut w = World::new();
    let c = w.app(base("com.t.caller").queries_package("com.t.target"));
    assert!(w.sees(c, "com.t.target"));
    let c2 = w.app(base("com.t.caller2").queries_package("com.t.other"));
    assert!(!w.sees(c2, "com.t.target"));
    // visibility is directional
    assert!(!w.sees(Caller::new(w.e.uid("com.t.target")), "com.t.caller"));
}

#[test]
fn queries_intent_matches_exported_filters_only() {
    let mut w = World::new();
    // https view with a host: matches the Web activity
    let c = w.app(base("com.t.c1").queries_intent(Intent::new(ACTION_VIEW).with_data("https://t.example.com/path")));
    assert!(w.sees(c, "com.t.target"));
    // wrong host
    let c = w.app(base("com.t.c2").queries_intent(Intent::new(ACTION_VIEW).with_data("https://other.org/")));
    assert!(!w.sees(c, "com.t.target"));
    // wildcard host in <queries> (data host="*")
    let c = w.app(base("com.t.c3").queries_intent(Intent::new(ACTION_VIEW).with_data("https://*/")));
    assert!(w.sees(c, "com.t.target"), "wildcard host");
    // wildcard scheme
    let c = w.app(base("com.t.c4").queries_intent(Intent::new(ACTION_VIEW).with_data("*://t.example.com/")));
    assert!(w.sees(c, "com.t.target"), "wildcard scheme");
    // a non-exported component never makes the package visible
    let c = w.app(base("com.t.c5").queries_intent(Intent::new("com.t.PRIVATE")));
    assert!(!w.sees(c, "com.t.target"));
    // services count
    let c = w.app(base("com.t.c6").queries_intent(Intent::new("com.t.SERVICE")));
    assert!(w.sees(c, "com.t.target"));
    // category mismatch: the <queries> intent categories must be in the filter
    let c = w.app(base("com.t.c7").queries_intent(Intent::new(ACTION_VIEW).with_data("https://t.example.com/").with_category("custom.CATEGORY")));
    assert!(!w.sees(c, "com.t.target"));
    // action wildcard
    let c = w.app(base("com.t.c8").queries_intent(Intent::new("*")));
    assert!(w.sees(c, "com.t.target"));
}

#[test]
fn queries_for_a_protected_broadcast_receiver_do_not_expose_the_package() {
    let mut w = World::new();
    // PACKAGE_ADDED is protected: a <queries> intent for it must not reveal the target's receiver
    w.e.must_install(&base("com.sys.owner").protected_broadcast(ACTION_PACKAGE_ADDED).build());
    let c = w.app(base("com.t.c1").queries_intent(Intent::new(ACTION_PACKAGE_ADDED)));
    assert!(!w.sees(c, "com.t.target"));
    // a non protected receiver action does
    w.e.must_install(&base("com.t.rcv").receiver("com.t.rcv.R", true, &[IntentFilter::new().action("com.t.CUSTOM_BROADCAST")]).build());
    let c = w.app(base("com.t.c2").queries_intent(Intent::new("com.t.CUSTOM_BROADCAST")));
    assert!(w.sees(c, "com.t.rcv"));
}

#[test]
fn queries_provider_authority() {
    let mut w = World::new();
    let c = w.app(base("com.t.c1").queries_provider("com.t.authority"));
    assert!(w.sees(c, "com.t.target"));
    // a private provider's authority does not count
    let c = w.app(base("com.t.c2").queries_provider("com.t.private.authority"));
    assert!(!w.sees(c, "com.t.target"));
    assert!(w.e.pm.resolve_content_provider(c, "com.t.authority", 0, 0).is_none());
    let c1 = Caller::new(w.e.uid("com.t.c1"));
    assert_eq!(w.e.pm.resolve_content_provider(c1, "com.t.authority", 0, 0).unwrap().c.name, "com.t.target.Prov");
}

#[test]
fn same_shared_uid_always_sees_each_other() {
    let mut w = World::new();
    let a = w.app(base("com.t.a").shared_user("com.t.uid"));
    w.app(base("com.t.b").shared_user("com.t.uid"));
    assert!(w.sees(a, "com.t.b"));
    // a sibling's <queries> apply to the whole uid
    let a2 = w.app(base("com.t.c").shared_user("com.t.uid2").queries_package("com.t.target"));
    let d = w.app(base("com.t.d").shared_user("com.t.uid2"));
    assert!(w.sees(a2, "com.t.target") && w.sees(d, "com.t.target"));
    assert!(!w.sees(a, "com.t.target"));
}

#[test]
fn force_queryable_rules() {
    let mut cfg = Config::default();
    cfg.force_queryable_packages = vec!["com.cfg.queryable".into()];
    let mut e = TestEnv::with_config(cfg);
    // platform package + a platform-signed app
    e.fs.put_apk("/system/framework-pkgs/fw/fw.apk", &PkgBuilder::new("android").signed_by(b"PLATFORM").build(), 1);
    e.put_system_app("/system/app", &base("com.sys.flagged").force_queryable().build());
    e.put_system_app("/system/app", &base("com.sys.plain").build());
    e.put_system_app("/system/app", &base("com.cfg.queryable").build());
    e.put_system_app("/system/app", &base("com.sys.platformsigned").signed_by(b"PLATFORM").build());
    e.boot_with_framework();
    let w = World { e };
    let mut w = w;
    w.e.must_install(&base("com.third.forcequeryable").force_queryable().build());
    let c = w.app(base("com.t.caller"));
    assert!(w.sees(c, "com.sys.flagged"), "forceQueryable in a system app's manifest");
    assert!(!w.sees(c, "com.sys.plain"));
    assert!(w.sees(c, "com.cfg.queryable"), "config_forceQueryablePackages");
    assert!(w.sees(c, "com.sys.platformsigned"), "signed with the platform key");
    assert!(!w.sees(c, "com.third.forcequeryable"), "forceQueryable is honoured for system apps only");
    assert!(w.sees(c, "android"), "the platform package itself is system signed");
}

#[test]
fn system_apps_queryable_switch() {
    let mut cfg = Config::default();
    cfg.system_apps_queryable = true;
    let mut e = TestEnv::with_config(cfg);
    e.put_system_app("/system/app", &base("com.sys.plain").build());
    e.boot();
    let mut w = World { e };
    w.e.must_install(&base("com.third.app").build());
    let c = w.app(base("com.t.caller"));
    assert!(w.sees(c, "com.sys.plain"));
    assert!(!w.sees(c, "com.third.app"));
}

#[test]
fn filtering_can_be_switched_off() {
    let mut cfg = Config::default();
    cfg.filtering_enabled = false;
    let mut e = TestEnv::with_config(cfg);
    e.boot();
    let mut w = World { e };
    w.e.must_install(&target());
    let c = w.app(base("com.t.caller"));
    assert!(w.sees(c, "com.t.target"));
}

#[test]
fn an_app_sees_its_installer_and_initiator() {
    let mut w = World::new();
    w.e.must_install(&base("com.store").build());
    w.e.must_install(&base("com.initiator").build());
    let r = w.e.install_with(&base("com.t.app").build(), &[], |p| {
        p.installer_package_name = Some("com.store".into());
        p.initiating_package_name = Some("com.initiator".into());
    });
    assert!(r.ok());
    let c = Caller::new(r.uid);
    assert!(w.sees(c, "com.store"));
    assert!(w.sees(c, "com.initiator"));
    assert!(!w.sees(c, "com.t.target"));
    // the installer does not see the app (directional)
    assert!(!w.sees(Caller::new(w.e.uid("com.store")), "com.t.app"));
    let info = w.e.pm.get_install_source_info(c, "com.t.app", 0).unwrap();
    assert_eq!(info.installing_package_name.as_deref(), Some("com.store"));
    assert_eq!(info.initiating_package_name.as_deref(), Some("com.initiator"));
}

#[test]
fn install_source_hides_invisible_installers() {
    let mut w = World::new();
    w.e.must_install(&base("com.store").build());
    let r = w.e.install_with(&base("com.t.app").build(), &[], |p| p.installer_package_name = Some("com.store".into()));
    assert!(r.ok());
    // a third app that can see com.t.app but not the store
    let c = w.app(base("com.t.viewer").queries_package("com.t.app"));
    let info = w.e.pm.get_install_source_info(c, "com.t.app", 0).unwrap();
    assert_eq!(info.installing_package_name, None);
    assert_eq!(info.initiating_package_name, None);
    assert_eq!(w.e.pm.get_installer_package_name(c, "com.t.app").unwrap(), None);
}

#[test]
fn implicit_access_grants() {
    let mut w = World::new();
    let c = w.app(base("com.t.caller"));
    let tuid = w.e.uid("com.t.target");
    assert!(!w.sees(c, "com.t.target"));
    // the target started the caller (activity manager records the interaction): the caller may now see it
    assert!(w.e.pm.grant_implicit_access(c.uid, tuid, false));
    assert!(!w.e.pm.grant_implicit_access(c.uid, tuid, false), "second grant is a no-op");
    assert!(w.sees(c, "com.t.target"));
    assert!(!w.e.pm.grant_implicit_access(c.uid, c.uid, false), "self grants are ignored");
    // an update of the *target* drops non-retained grants...
    w.e.must_install(&{
        let mut t = target();
        t.version_code = 2;
        t.apks[0].version_code = 2;
        t
    });
    assert!(!w.sees(c, "com.t.target"));
    // ...retained ones survive
    w.e.pm.grant_implicit_access(c.uid, tuid, true);
    w.e.must_install(&{
        let mut t = target();
        t.version_code = 3;
        t.apks[0].version_code = 3;
        t
    });
    assert!(w.sees(c, "com.t.target"));
}

#[test]
fn make_uid_visible_and_make_provider_visible_are_system_only() {
    let mut w = World::new();
    let c = w.app(base("com.t.caller"));
    let tuid = w.e.uid("com.t.target");
    assert!(w.e.pm.make_uid_visible(c, c.app_id(), tuid).is_err());
    w.e.pm.make_uid_visible(Caller::system(), c.app_id(), tuid).unwrap();
    assert!(w.sees(c, "com.t.target"));
    let c2 = w.app(base("com.t.caller2"));
    assert!(!w.sees(c2, "com.t.target"));
    assert!(w.e.pm.make_provider_visible(c2, c2.app_id(), "com.t.authority").is_err());
    w.e.pm.make_provider_visible(Caller::system(), c2.app_id(), "com.t.authority").unwrap();
    assert!(w.sees(c2, "com.t.target"));
}

#[test]
fn uses_library_and_uses_permission_make_the_provider_visible() {
    let mut w = World::new();
    w.e.must_install(&base("com.lib.provider").declares_library("org.shared", LIB_DYNAMIC, -1).permission("com.lib.PERM", 0).build());
    let c = w.app(base("com.t.c1").uses_library("org.shared", true));
    assert!(w.sees(c, "com.lib.provider"));
    let c = w.app(base("com.t.c2").uses_permission("com.lib.PERM"));
    assert!(w.sees(c, "com.lib.provider"));
    let c = w.app(base("com.t.c3"));
    assert!(!w.sees(c, "com.lib.provider"));
}

#[test]
fn package_added_later_is_visible_to_earlier_queriers() {
    // order independence: the querying app is installed first
    let mut e = TestEnv::new();
    e.boot();
    let r = e.must_install(&base("com.t.caller").queries_intent(Intent::new("com.t.SERVICE")).build());
    let c = Caller::new(r.uid);
    assert!(e.pm.get_package_info(c, "com.t.target", 0, 0).is_none());
    e.must_install(&target());
    assert!(e.pm.get_package_info(c, "com.t.target", 0, 0).is_some());
}

#[test]
fn queries_apply_to_resolution() {
    let mut w = World::new();
    let blind = w.app(base("com.t.blind"));
    let sighted = w.app(base("com.t.sighted").queries_package("com.t.target"));
    let view = Intent::new(ACTION_VIEW).with_category(CATEGORY_BROWSABLE).with_data("https://t.example.com/x");
    assert!(w.e.pm.query_intent_activities(blind, &view, None, 0, 0).is_empty());
    assert_eq!(w.e.pm.query_intent_activities(sighted, &view, None, 0, 0).len(), 1);
    assert!(w.e.pm.resolve_intent(blind, &view, None, 0, 0).is_none());
    // the system (resolve for start) sees through the filter
    assert_eq!(w.e.pm.query_intent_activities_internal(blind, &view, None, 0, 0, true).len(), 1);
    // services and receivers
    let svc = Intent::new("com.t.SERVICE");
    assert!(w.e.pm.query_intent_services(blind, &svc, None, 0, 0).is_empty());
    assert!(w.e.pm.resolve_service(blind, &svc, None, 0, 0).is_none());
    assert_eq!(w.e.pm.query_intent_services(sighted, &svc, None, 0, 0).len(), 1);
    assert_eq!(w.e.pm.query_intent_services_internal(blind, &svc, None, 0, 0, true).len(), 1);
    // explicit components are filtered too (unless resolving to start)
    let explicit = Intent::explicit(ComponentName::new("com.t.target", "com.t.target.Web"));
    assert!(w.e.pm.query_intent_activities(blind, &explicit, None, 0, 0).is_empty());
    assert_eq!(w.e.pm.query_intent_activities_internal(blind, &explicit, None, 0, 0, true).len(), 1);
    // a non-exported component is only reachable through the visibility filter when resolving to start
    // (the activity manager rejects the start itself, `ActivityStarter`: "not exported from uid")
    let private = Intent::explicit(ComponentName::new("com.t.target", "com.t.target.Private"));
    assert!(w.e.pm.query_intent_activities_internal(blind, &private, None, 0, 0, true).is_empty(), "invisible + not exported + not same app: blocked");
    assert_eq!(w.e.pm.query_intent_activities_internal(sighted, &private, None, 0, 0, true).len(), 1);
    assert_eq!(w.e.pm.query_intent_activities_internal(Caller::new(w.e.uid("com.t.target")), &private, None, 0, 0, true).len(), 1);
    // content providers
    assert!(w.e.pm.query_intent_content_providers(blind, &Intent::explicit(ComponentName::new("com.t.target", "com.t.target.Prov")), None, 0, 0).is_empty());
    assert_eq!(w.e.pm.query_intent_content_providers(sighted, &Intent::explicit(ComponentName::new("com.t.target", "com.t.target.Prov")), None, 0, 0).len(), 1);
}

#[test]
fn can_package_query_reports_per_target() {
    let mut w = World::new();
    let c = w.app(base("com.t.caller").queries_package("com.t.target"));
    let _ = c;
    w.e.must_install(&base("com.t.hidden").build());
    let r = w.e.pm.can_package_query(Caller::system(), "com.t.caller", &["com.t.target".to_string(), "com.t.hidden".to_string(), "com.nonexistent".to_string()], 0).unwrap();
    assert_eq!(r, vec![true, false, false]);
    assert!(w.e.pm.can_package_query(Caller::system(), "com.nonexistent", &[], 0).is_err());
}

#[test]
fn uninstalled_packages_are_filtered_by_install_source_queries() {
    let mut w = World::new();
    w.e.must_install(&base("com.store").build());
    let r = w.e.install_with(&base("com.t.app").build(), &[], |p| p.installer_package_name = Some("com.store".into()));
    assert!(r.ok());
    w.e.pm.delete_package(Caller::system(), "com.store", -1, USER_ALL, 0);
    let info = w.e.pm.get_install_source_info(Caller::system(), "com.t.app", 0).unwrap();
    assert_eq!(info.installing_package_name, None, "the installer is gone");
}

#[test]
fn shared_user_caller_with_one_legacy_member_is_not_filtered() {
    let mut w = World::new();
    let a = w.app(base("com.t.new").shared_user("com.t.uid"));
    w.app(base("com.t.legacy").shared_user("com.t.uid").target_sdk(29));
    assert!(w.sees(a, "com.t.target"), "any exempt member exempts the uid (`FILTER_APPLICATION_QUERY` per package)");
}
