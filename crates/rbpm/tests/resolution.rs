//! Intent resolution: ordering, defaults, the chooser, preferred activities, explicit components, flags.

use rbpm::consts::*;
use rbpm::host::*;
use rbpm::info::ResolveInfo;
use rbpm::intent::*;
use rbpm::model::*;
use rbpm::testing::*;
use rbpm::{Caller, Config};

fn app(name: &str) -> PkgBuilder {
    PkgBuilder::new(name)
}

fn view_filter(prio: i32) -> IntentFilter {
    IntentFilter::new().action(ACTION_VIEW).category(CATEGORY_DEFAULT).scheme("https").priority(prio)
}

fn names(v: &[ResolveInfo]) -> Vec<String> {
    v.iter().map(|r| r.component_name().unwrap().flatten()).collect()
}

fn env_with(pkgs: &[ParsedPackage]) -> TestEnv {
    let mut e = TestEnv::new();
    e.boot();
    for p in pkgs {
        e.must_install(p);
    }
    e
}

const SYS: Caller = Caller { uid: 1000, pid: 0 };

/// Only a PRIVILEGED app (priv-app) can define an activity filter priority > 0 (`ComponentResolver.adjustPriority`; oracle probe
/// `pm.query_activities.priority_order`): these tests need priority-bearing apps, so they live in /system/priv-app.
fn env_priv(pkgs: &[ParsedPackage]) -> TestEnv {
    let mut e = TestEnv::new();
    for p in pkgs {
        e.put_system_app("/system/priv-app", p);
    }
    e.boot();
    e
}

#[test]
fn a_third_party_app_cannot_define_an_activity_priority_above_zero() {
    let e = env_with(&[app("com.a").activity("com.a.A", true, &[view_filter(0)]).build(), app("com.b").activity("com.b.A", true, &[view_filter(7)]).build()]);
    let r = e.pm.query_intent_activities(SYS, &open_https(), None, 0, 0);
    assert_eq!(r.iter().map(|x| x.priority).collect::<Vec<_>>(), vec![0, 0]);
    // and so the chooser (not com.b) answers `resolveActivity`
    assert!(e.pm.resolve_intent(SYS, &open_https(), None, 0, 0).unwrap().component_name().unwrap().flatten().contains("ResolverActivity"));
}

fn open_https() -> Intent {
    Intent::new(ACTION_VIEW).with_data("https://example.com/").with_category(CATEGORY_DEFAULT)
}

#[test]
fn results_are_sorted_by_priority_then_match_then_package() {
    // priorities > 0 need priv-apps (see env_priv); third-party filters count as 0
    let mut e = TestEnv::new();
    e.put_system_app("/system/priv-app", &app("com.a.high").activity("com.a.high.A", true, &[view_filter(10)]).build());
    e.put_system_app("/system/priv-app", &app("com.b.neg").activity("com.b.neg.A", true, &[view_filter(-5)]).build());
    e.boot();
    e.must_install(&app("com.z.low").activity("com.z.low.A", true, &[view_filter(0)]).build());
    e.must_install(&app("com.m.low").activity("com.m.low.A", true, &[view_filter(0)]).build());
    let r = e.pm.query_intent_activities(SYS, &open_https(), None, 0, 0);
    // priority desc; equal priority: package name asc (final tie-break of RESOLVE_PRIORITY_SORTER)
    assert_eq!(names(&r), vec!["com.a.high/com.a.high.A", "com.m.low/com.m.low.A", "com.z.low/com.z.low.A", "com.b.neg/com.b.neg.A"]);
    assert_eq!(r[0].priority, 10);
    assert_eq!(r[3].priority, -5);
}

#[test]
fn default_category_and_match_quality_break_ties() {
    // same priority: isDefault first, then a better data match, then system apps
    let e = env_with(&[
        app("com.a.nodefault").activity("com.a.nodefault.A", true, &[IntentFilter::new().action(ACTION_VIEW).scheme("https")]).build(),
        app("com.b.default").activity("com.b.default.A", true, &[view_filter(0)]).build(),
        app("com.c.host").activity("com.c.host.A", true, &[view_filter(0).authority("example.com", None)]).build(),
    ]);
    // (no CATEGORY_DEFAULT in the intent: a filter without it still matches; with it in the intent it would not)
    let plain = Intent::new(ACTION_VIEW).with_data("https://example.com/");
    let r = e.pm.query_intent_activities(SYS, &plain, None, 0, 0);
    assert_eq!(names(&r), vec!["com.c.host/com.c.host.A", "com.b.default/com.b.default.A", "com.a.nodefault/com.a.nodefault.A"]);
    assert_eq!(e.pm.query_intent_activities(SYS, &open_https(), None, 0, 0).len(), 2, "intent categories must all be in the filter");
    assert!(r[0].match_ > r[1].match_);
    assert_eq!(r[0].match_ & MATCH_CATEGORY_MASK, MATCH_CATEGORY_HOST);
    assert!(r[0].is_default && !r[2].is_default);
    // MATCH_DEFAULT_ONLY drops the filter without CATEGORY_DEFAULT
    let r = e.pm.query_intent_activities(SYS, &plain, None, MATCH_DEFAULT_ONLY, 0);
    assert_eq!(r.len(), 2);
}

#[test]
fn system_apps_sort_before_third_party_at_equal_rank() {
    let mut e = TestEnv::new();
    e.put_system_app("/system/app", &app("com.z.sys").activity("com.z.sys.A", true, &[view_filter(0)]).build());
    e.boot();
    e.must_install(&app("com.a.user").activity("com.a.user.A", true, &[view_filter(0)]).build());
    let r = e.pm.query_intent_activities(SYS, &open_https(), None, 0, 0);
    assert_eq!(names(&r), vec!["com.z.sys/com.z.sys.A", "com.a.user/com.a.user.A"]);
    assert!(r[0].system);
}

#[test]
fn a_component_is_reported_once_even_with_several_matching_filters() {
    let e = env_with(&[app("com.a").activity("com.a.A", true, &[view_filter(0), view_filter(5).authority("example.com", None), IntentFilter::new().action(ACTION_VIEW).scheme("https")]).build()]);
    let r = e.pm.query_intent_activities(SYS, &open_https(), None, 0, 0);
    assert_eq!(r.len(), 1);
    // the first matching filter in declaration order is the one reported
    assert_eq!(r[0].priority, 0);
}

#[test]
fn intent_with_nothing_resolves_to_nothing() {
    let e = env_with(&[app("com.a").launcher_activity("com.a.Main").build()]);
    assert!(e.pm.query_intent_activities(SYS, &Intent::default(), None, 0, 0).is_empty());
    // but an explicit package makes `getLaunchIntent`-style queries work with an action
    let main = Intent::new(ACTION_MAIN).with_category(CATEGORY_LAUNCHER).with_package("com.a");
    assert_eq!(e.pm.query_intent_activities(SYS, &main, None, 0, 0).len(), 1);
    // package restriction: other packages are excluded
    let other = Intent::new(ACTION_MAIN).with_category(CATEGORY_LAUNCHER).with_package("com.b");
    assert!(e.pm.query_intent_activities(SYS, &other, None, 0, 0).is_empty());
}

#[test]
fn single_match_ambiguity_and_chooser() {
    let e = env_with(&[app("com.a").activity("com.a.A", true, &[view_filter(0)]).build(), app("com.b").activity("com.b.A", true, &[view_filter(0)]).build()]);
    // two equal candidates: the chooser (ResolverActivity)
    let r = e.pm.resolve_intent(SYS, &open_https(), None, 0, 0).unwrap();
    assert!(r.is_resolver);
    assert_eq!(r.component_name().unwrap().flatten(), "android/com.android.internal.app.ResolverActivity");
    // a type nobody handles: nothing
    let none = Intent::new(ACTION_VIEW).with_data("ftp://example.com/");
    assert!(e.pm.resolve_intent(SYS, &none, None, 0, 0).is_none());
    // one candidate: that one
    let e2 = env_with(&[app("com.a").activity("com.a.A", true, &[view_filter(0)]).build()]);
    let r = e2.pm.resolve_intent(SYS, &open_https(), None, 0, 0).unwrap();
    assert!(!r.is_resolver);
    assert_eq!(r.component_name().unwrap().flatten(), "com.a/com.a.A");
}

#[test]
fn higher_priority_beats_the_chooser() {
    let e = env_priv(&[app("com.a").activity("com.a.A", true, &[view_filter(0)]).build(), app("com.b").activity("com.b.A", true, &[view_filter(1)]).build()]);
    let r = e.pm.resolve_intent(SYS, &open_https(), None, 0, 0).unwrap();
    assert_eq!(r.component_name().unwrap().flatten(), "com.b/com.b.A");
    // a default-category activity beats a non default one of the same priority
    let e = env_priv(&[app("com.a").activity("com.a.A", true, &[IntentFilter::new().action(ACTION_VIEW).scheme("https")]).build(), app("com.b").activity("com.b.A", true, &[view_filter(0)]).build()]);
    assert_eq!(e.pm.resolve_intent(SYS, &open_https(), None, 0, 0).unwrap().component_name().unwrap().flatten(), "com.b/com.b.A");
}

#[test]
fn chooser_shows_the_package_label_when_all_options_are_one_package() {
    let e = env_with(&[app("com.a").activity("com.a.A", true, &[view_filter(0)]).activity("com.a.B", true, &[view_filter(0)]).build()]);
    let mut i = open_https();
    i.package = Some("com.a".into());
    let r = e.pm.resolve_intent(SYS, &i, None, 0, 0).unwrap();
    assert!(r.is_resolver);
    assert_eq!(r.resolve_package_name.as_deref(), Some("com.a"));
}

#[test]
fn preferred_activity_wins_when_the_candidate_set_is_unchanged() {
    let mut e = env_with(&[app("com.a").activity("com.a.A", true, &[view_filter(0)]).build(), app("com.b").activity("com.b.A", true, &[view_filter(0)]).build()]);
    let set = vec![ComponentName::new("com.a", "com.a.A"), ComponentName::new("com.b", "com.b.A")];
    let ri = e.pm.query_intent_activities(SYS, &open_https(), None, 0, 0);
    let m = ri[0].match_;
    e.pm.add_preferred_activity(SYS, view_filter(0), m, set.clone(), ComponentName::new("com.b", "com.b.A"), 0, false).unwrap();
    let r = e.pm.resolve_intent(SYS, &open_https(), None, 0, 0).unwrap();
    assert_eq!(r.component_name().unwrap().flatten(), "com.b/com.b.A");
    // a new candidate appears: the saved set no longer matches -> chooser again
    e.must_install(&app("com.c").activity("com.c.A", true, &[view_filter(0)]).build());
    assert!(e.pm.resolve_intent(SYS, &open_https(), None, 0, 0).unwrap().is_resolver);
    // it survives a restart
    let mut e = env_with(&[app("com.a").activity("com.a.A", true, &[view_filter(0)]).build(), app("com.b").activity("com.b.A", true, &[view_filter(0)]).build()]);
    let m = e.pm.query_intent_activities(SYS, &open_https(), None, 0, 0)[0].match_;
    e.pm.add_preferred_activity(SYS, view_filter(0), m, set, ComponentName::new("com.a", "com.a.A"), 0, false).unwrap();
    e.reboot();
    e.boot();
    assert_eq!(e.pm.resolve_intent(SYS, &open_https(), None, 0, 0).unwrap().component_name().unwrap().flatten(), "com.a/com.a.A");
    assert_eq!(e.pm.get_preferred_activities(Some("com.a")).len(), 1);
    e.pm.clear_package_preferred_activities(SYS, "com.a").unwrap();
    assert!(e.pm.resolve_intent(SYS, &open_https(), None, 0, 0).unwrap().is_resolver);
}

#[test]
fn preferred_activity_requires_privilege_and_a_valid_filter() {
    let mut e = env_with(&[app("com.a").activity("com.a.A", true, &[view_filter(0)]).build()]);
    let c = ComponentName::new("com.a", "com.a.A");
    assert!(e.pm.add_preferred_activity(Caller::new(10555), view_filter(0), 0, vec![], c.clone(), 0, false).is_err());
    assert!(e.pm.add_preferred_activity(SYS, IntentFilter::new(), 0, vec![], c, 0, false).is_err(), "needs an action");
}

#[test]
fn default_browser_resolves_web_intents() {
    let mut e = TestEnv::new();
    e.boot();
    let browser = |n: &str| app(n).activity(&format!("{n}.Main"), true, &[IntentFilter::new().action(ACTION_VIEW).category(CATEGORY_DEFAULT).category(CATEGORY_BROWSABLE).scheme("http").scheme("https")]).build();
    e.must_install(&browser("com.browser.one"));
    e.must_install(&browser("com.browser.two"));
    let web = Intent::new(ACTION_VIEW).with_category(CATEGORY_BROWSABLE).with_category(CATEGORY_DEFAULT).with_data("https://example.com/");
    let r = e.pm.resolve_intent(SYS, &web, None, 0, 0).unwrap();
    assert!(r.is_resolver && r.handle_all_web_data_uri, "all candidates are browsers");
    // BROWSER role holder
    e.host.set_role(ROLE_BROWSER, &["com.browser.two"]);
    assert_eq!(e.pm.resolve_intent(SYS, &web, None, 0, 0).unwrap().package_name(), Some("com.browser.two"));
    assert_eq!(e.pm.default_browser_package(0).as_deref(), Some("com.browser.two"));
    // settings fallback when no role holder
    e.host.set_role(ROLE_BROWSER, &[]);
    assert!(e.pm.set_default_browser_package(SYS, Some("com.browser.one"), 0).unwrap());
    assert_eq!(e.pm.resolve_intent(SYS, &web, None, 0, 0).unwrap().package_name(), Some("com.browser.one"));
    assert!(!e.pm.set_default_browser_package(SYS, Some("com.nobody"), 0).unwrap());
    assert!(e.pm.set_default_browser_package(Caller::new(10999), Some("com.browser.one"), 0).is_err());
    // `Intent.isWebIntent` is VIEW + http(s) data (`hasWebURI`): apps start links without BROWSABLE, the default browser applies to them too
    let plain = Intent::new(ACTION_VIEW).with_category(CATEGORY_DEFAULT).with_data("http://x/");
    assert_eq!(e.pm.resolve_intent(SYS, &plain, None, 0, 0).unwrap().package_name(), Some("com.browser.one"));
    // other schemes are not affected
    let custom = Intent::new(ACTION_VIEW).with_category(CATEGORY_DEFAULT).with_data("ftp://x/");
    assert!(e.pm.resolve_intent(SYS, &custom, None, 0, 0).map_or(true, |r| r.is_resolver || r.package_name() != Some("com.browser.one")));
}

#[test]
fn explicit_components() {
    let mut e = env_with(&[app("com.a").activity("com.a.Exp", true, &[]).activity("com.a.Off", true, &[]).service("com.a.Svc", true, &[]).provider("com.a.Prov", "com.a.auth", true).receiver("com.a.Rcv", true, &[]).build()]);
    let exp = Intent::explicit(ComponentName::new("com.a", "com.a.Exp"));
    let r = e.pm.resolve_intent(SYS, &exp, None, 0, 0).unwrap();
    assert_eq!(r.component_name().unwrap().flatten(), "com.a/com.a.Exp");
    assert_eq!(r.priority, 0);
    assert!(e.pm.resolve_intent(SYS, &Intent::explicit(ComponentName::new("com.a", "com.a.Nope")), None, 0, 0).is_none());
    assert!(e.pm.resolve_intent(SYS, &Intent::explicit(ComponentName::new("com.nope", "com.nope.A")), None, 0, 0).is_none());
    // disabled component: excluded unless MATCH_DISABLED_COMPONENTS
    e.pm.set_component_enabled_setting(SYS, &ComponentName::new("com.a", "com.a.Off"), COMPONENT_ENABLED_STATE_DISABLED, DONT_KILL_APP, 0, None).unwrap();
    let off = Intent::explicit(ComponentName::new("com.a", "com.a.Off"));
    assert!(e.pm.resolve_intent(SYS, &off, None, 0, 0).is_none());
    assert!(e.pm.resolve_intent(SYS, &off, None, MATCH_DISABLED_COMPONENTS, 0).is_some());
    // services / receivers / providers by explicit component
    assert!(e.pm.resolve_service(SYS, &Intent::explicit(ComponentName::new("com.a", "com.a.Svc")), None, 0, 0).is_some());
    assert_eq!(e.pm.query_intent_receivers(SYS, &Intent::explicit(ComponentName::new("com.a", "com.a.Rcv")), None, 0, 0).len(), 1);
    assert_eq!(e.pm.query_intent_content_providers(SYS, &Intent::explicit(ComponentName::new("com.a", "com.a.Prov")), None, 0, 0).len(), 1);
    // a service component given to activity resolution does not match
    assert!(e.pm.resolve_intent(SYS, &Intent::explicit(ComponentName::new("com.a", "com.a.Svc")), None, 0, 0).is_none());
}

#[test]
fn disabled_components_and_apps_do_not_resolve() {
    let mut e = env_with(&[app("com.a").activity("com.a.A", true, &[view_filter(0)]).build(), app("com.b").activity("com.b.A", true, &[view_filter(0)]).build()]);
    e.pm.set_component_enabled_setting(SYS, &ComponentName::new("com.a", "com.a.A"), COMPONENT_ENABLED_STATE_DISABLED, DONT_KILL_APP, 0, None).unwrap();
    assert_eq!(names(&e.pm.query_intent_activities(SYS, &open_https(), None, 0, 0)), vec!["com.b/com.b.A"]);
    assert_eq!(e.pm.query_intent_activities(SYS, &open_https(), None, MATCH_DISABLED_COMPONENTS, 0).len(), 2);
    // a manifest-disabled component is also hidden, and a user ENABLED overrides it
    let mut a = app("com.c").activity("com.c.A", true, &[view_filter(0)]).build();
    a.activities[0].c.enabled = false;
    e.must_install(&a);
    assert_eq!(e.pm.query_intent_activities(SYS, &open_https(), None, 0, 0).len(), 1);
    e.pm.set_component_enabled_setting(SYS, &ComponentName::new("com.c", "com.c.A"), COMPONENT_ENABLED_STATE_ENABLED, DONT_KILL_APP, 0, None).unwrap();
    assert_eq!(e.pm.query_intent_activities(SYS, &open_https(), None, 0, 0).len(), 2);
    // disabling the whole application
    e.pm.set_application_enabled_setting(SYS, "com.b", COMPONENT_ENABLED_STATE_DISABLED, DONT_KILL_APP, 0, None).unwrap();
    assert_eq!(names(&e.pm.query_intent_activities(SYS, &open_https(), None, 0, 0)), vec!["com.c/com.c.A"]);
    // DISABLED_UNTIL_USED only shows up with MATCH_DISABLED_UNTIL_USED_COMPONENTS
    e.pm.set_application_enabled_setting(SYS, "com.b", COMPONENT_ENABLED_STATE_DISABLED_UNTIL_USED, DONT_KILL_APP, 0, None).unwrap();
    assert_eq!(e.pm.query_intent_activities(SYS, &open_https(), None, 0, 0).len(), 1);
    assert_eq!(e.pm.query_intent_activities(SYS, &open_https(), None, MATCH_DISABLED_UNTIL_USED_COMPONENTS, 0).len(), 2);
    // an app-level manifest disabled application hides everything of it
    e.must_install(&app("com.d").app_enabled(false).activity("com.d.A", true, &[view_filter(0)]).build());
    assert_eq!(e.pm.query_intent_activities(SYS, &open_https(), None, 0, 0).len(), 1);
    e.pm.set_application_enabled_setting(SYS, "com.d", COMPONENT_ENABLED_STATE_ENABLED, DONT_KILL_APP, 0, None).unwrap();
    assert_eq!(e.pm.query_intent_activities(SYS, &open_https(), None, 0, 0).len(), 2);
}

#[test]
fn match_system_only_and_stopped_filtering() {
    let mut e = TestEnv::new();
    e.put_system_app("/system/app", &app("com.sys").activity("com.sys.A", true, &[view_filter(0)]).build());
    e.boot();
    e.must_install(&app("com.user").activity("com.user.A", true, &[view_filter(0)]).build());
    assert_eq!(e.pm.query_intent_activities(SYS, &open_https(), None, MATCH_SYSTEM_ONLY, 0).len(), 1);
    assert_eq!(e.pm.query_intent_activities(SYS, &open_https(), None, 0, 0).len(), 2);
    // safe mode == MATCH_SYSTEM_ONLY for everyone
    let mut cfg = Config::default();
    cfg.safe_mode = true;
    e.reboot_with(cfg);
    e.boot();
    assert_eq!(e.pm.query_intent_activities(SYS, &open_https(), None, 0, 0).len(), 1);
    // FLAG_EXCLUDE_STOPPED_PACKAGES: third party apps still in the stopped state do not receive the broadcast
    let mut cfg = Config::default();
    cfg.safe_mode = false;
    e.reboot_with(cfg);
    e.boot();
    let mut bc = Intent::new("com.example.BROADCAST");
    bc.flags |= 0x10;
    e.must_install(&app("com.rcv").receiver("com.rcv.R", true, &[IntentFilter::new().action("com.example.BROADCAST")]).build());
    assert!(e.pm.query_intent_receivers(SYS, &bc, None, 0, 0).is_empty(), "newly installed apps are stopped");
    assert_eq!(e.pm.query_intent_receivers(SYS, &Intent::new("com.example.BROADCAST"), None, 0, 0).len(), 1);
    e.pm.set_package_stopped_state(SYS, "com.rcv", false, 0).unwrap();
    assert_eq!(e.pm.query_intent_receivers(SYS, &bc, None, 0, 0).len(), 1);
}

#[test]
fn direct_boot_flags() {
    let mut e = env_with(&[]);
    let mut aware = app("com.aware").activity("com.aware.A", true, &[view_filter(0)]).build();
    aware.activities[0].c.direct_boot_aware = true;
    e.must_install(&aware);
    e.must_install(&app("com.unaware").activity("com.unaware.A", true, &[view_filter(0)]).build());
    // no opinion: both (user unlocked)
    assert_eq!(e.pm.query_intent_activities(SYS, &open_https(), None, 0, 0).len(), 2);
    assert_eq!(names(&e.pm.query_intent_activities(SYS, &open_https(), None, MATCH_DIRECT_BOOT_AWARE, 0)), vec!["com.aware/com.aware.A"]);
    assert_eq!(names(&e.pm.query_intent_activities(SYS, &open_https(), None, MATCH_DIRECT_BOOT_UNAWARE, 0)), vec!["com.unaware/com.unaware.A"]);
    assert_eq!(e.pm.query_intent_activities(SYS, &open_https(), None, MATCH_DIRECT_BOOT_AWARE | MATCH_DIRECT_BOOT_UNAWARE, 0).len(), 2);
}

#[test]
fn mime_types_and_data_matching() {
    let e = env_with(&[
        app("com.img").activity("com.img.A", true, &[IntentFilter::new().action("android.intent.action.SEND").category(CATEGORY_DEFAULT).mime("image/*")]).build(),
        app("com.txt").activity("com.txt.A", true, &[IntentFilter::new().action("android.intent.action.SEND").category(CATEGORY_DEFAULT).mime("text/plain")]).build(),
        app("com.any").activity("com.any.A", true, &[IntentFilter::new().action("android.intent.action.SEND").category(CATEGORY_DEFAULT).mime("*/*")]).build(),
        app("com.view").activity("com.view.A", true, &[IntentFilter::new().action(ACTION_VIEW).category(CATEGORY_DEFAULT).scheme("content").scheme("file").mime("video/mp4")]).build(),
    ]);
    let send = |t: &str| Intent::new("android.intent.action.SEND").with_type(t).with_category(CATEGORY_DEFAULT);
    assert_eq!(names(&e.pm.query_intent_activities(SYS, &send("image/png"), None, 0, 0)), vec!["com.any/com.any.A", "com.img/com.img.A"]);
    assert_eq!(e.pm.query_intent_activities(SYS, &send("text/plain"), None, 0, 0).len(), 2);
    assert_eq!(e.pm.query_intent_activities(SYS, &send("audio/mp3"), None, 0, 0).len(), 1, "only */*");
    // */* in the intent matches every typed filter
    assert_eq!(e.pm.query_intent_activities(SYS, &send("*/*"), None, 0, 0).len(), 3);
    // resolvedType argument overrides (content: uri with a provider-resolved type)
    let content = Intent::new(ACTION_VIEW).with_category(CATEGORY_DEFAULT).with_data("content://media/1");
    assert!(e.pm.query_intent_activities(SYS, &content, None, 0, 0).is_empty(), "no type, filter needs mp4");
    assert_eq!(names(&e.pm.query_intent_activities(SYS, &content, Some("video/mp4"), 0, 0)), vec!["com.view/com.view.A"]);
    let http = Intent::new(ACTION_VIEW).with_category(CATEGORY_DEFAULT).with_data("http://x/y.mp4");
    assert!(e.pm.query_intent_activities(SYS, &http, Some("video/mp4"), 0, 0).is_empty(), "scheme http is not content/file");
}

#[test]
fn get_resolved_filter_and_label_fields() {
    let mut f = view_filter(3);
    f.label_res = 0x7f010001;
    f.icon = 0x7f020002;
    let e = env_with(&[app("com.a").activity("com.a.A", true, &[f]).build()]);
    let r = e.pm.query_intent_activities(SYS, &open_https(), None, 0, 0);
    assert!(r[0].filter.is_none());
    assert_eq!(r[0].label_res, 0x7f010001);
    assert_eq!(r[0].icon, 0x7f020002);
    let r = e.pm.query_intent_activities(SYS, &open_https(), None, GET_RESOLVED_FILTER, 0);
    assert_eq!(r[0].filter.as_ref().unwrap().priority, 3);
}

#[test]
fn query_intent_activity_options() {
    let e = env_with(&[
        app("com.a").activity("com.a.Generic", true, &[IntentFilter::new().action("com.x.GENERIC").category(CATEGORY_DEFAULT)]).activity("com.a.Specific", true, &[IntentFilter::new().action("com.x.SPECIFIC").category(CATEGORY_DEFAULT)]).build(),
        app("com.b").activity("com.b.Generic", true, &[IntentFilter::new().action("com.x.GENERIC").category(CATEGORY_DEFAULT)]).build(),
    ]);
    let specific = Intent::new("com.x.SPECIFIC").with_category(CATEGORY_DEFAULT);
    let generic = Intent::new("com.x.GENERIC").with_category(CATEGORY_DEFAULT);
    let r = e.pm.query_intent_activity_options(SYS, &[specific], &generic, None, 0, 0);
    assert_eq!(names(&r), vec!["com.a/com.a.Specific", "com.a/com.a.Generic", "com.b/com.b.Generic"]);
    // a specific naming a component directly
    let r = e.pm.query_intent_activity_options(SYS, &[Intent::explicit(ComponentName::new("com.b", "com.b.Generic"))], &generic, None, 0, 0);
    assert_eq!(names(&r), vec!["com.b/com.b.Generic", "com.a/com.a.Generic"]);
}

#[test]
fn services_receivers_providers_resolution() {
    let e = env_with(&[
        app("com.a").service("com.a.S1", true, &[IntentFilter::new().action("com.x.BIND").priority(1)]).receiver("com.a.R", true, &[IntentFilter::new().action("com.x.EVENT").priority(2)]).provider("com.a.P", "com.a.auth", true).build(),
        app("com.b").service("com.b.S1", true, &[IntentFilter::new().action("com.x.BIND").priority(5)]).receiver("com.b.R", true, &[IntentFilter::new().action("com.x.EVENT")]).build(),
    ]);
    let bind = Intent::new("com.x.BIND");
    assert_eq!(names(&e.pm.query_intent_services(SYS, &bind, None, 0, 0)), vec!["com.b/com.b.S1", "com.a/com.a.S1"]);
    assert_eq!(e.pm.resolve_service(SYS, &bind, None, 0, 0).unwrap().component_name().unwrap().flatten(), "com.b/com.b.S1");
    assert!(e.pm.query_intent_services(SYS, &Intent::new("com.x.NOPE"), None, 0, 0).is_empty());
    let ev = Intent::new("com.x.EVENT");
    let rs = e.pm.query_intent_receivers(SYS, &ev, None, 0, 0);
    assert_eq!(names(&rs), vec!["com.a/com.a.R", "com.b/com.b.R"]);
    let mut pkg_ev = ev.clone();
    pkg_ev.package = Some("com.b".into());
    assert_eq!(names(&e.pm.query_intent_receivers(SYS, &pkg_ev, None, 0, 0)), vec!["com.b/com.b.R"]);
    // services and receivers are different namespaces
    assert!(e.pm.query_intent_services(SYS, &ev, None, 0, 0).is_empty());
    // resolveContentProvider by authority
    let pi = e.pm.resolve_content_provider(SYS, "com.a.auth", 0, 0).unwrap();
    assert_eq!(pi.c.name, "com.a.P");
    assert_eq!(pi.authority.as_deref(), Some("com.a.auth"));
    assert!(e.pm.resolve_content_provider(SYS, "com.nope", 0, 0).is_none());
}

#[test]
fn multiple_authorities_resolve_to_the_same_provider() {
    let e = env_with(&[app("com.a").provider("com.a.P", "one;two;three", true).build()]);
    for a in ["one", "two", "three"] {
        assert_eq!(e.pm.resolve_content_provider(SYS, a, 0, 0).unwrap().c.name, "com.a.P", "{a}");
    }
    assert_eq!(e.pm.resolve_content_provider(SYS, "two", 0, 0).unwrap().authority.as_deref(), Some("one;two;three"));
}

#[test]
fn home_activities_use_the_rubisco_shell() {
    let mut cfg = Config::default();
    cfg.home_package = Some("rubisco.shell".into());
    let mut e = TestEnv::with_config(cfg);
    e.put_system_app("/system/priv-app", &app("rubisco.shell").home_activity("rubisco.shell.Home", 0).build());
    e.put_system_app("/system/app", &app("com.other.launcher").home_activity("com.other.launcher.Home", 5).build());
    e.boot();
    let mut cands = vec![];
    let home = e.pm.get_home_activities(SYS, &mut cands, 0);
    assert_eq!(home.unwrap().flatten(), "rubisco.shell/rubisco.shell.Home");
    // all HOME activities are candidates, highest priority first
    assert_eq!(names(&cands), vec!["com.other.launcher/com.other.launcher.Home", "rubisco.shell/rubisco.shell.Home"]);
    // the HOME role holder wins over the configured package
    e.host.set_role(ROLE_HOME, &["com.other.launcher"]);
    assert_eq!(e.pm.get_home_activities(SYS, &mut cands, 0).unwrap().flatten(), "com.other.launcher/com.other.launcher.Home");
    e.host.set_role(ROLE_HOME, &[]);
    // set_home_activity
    e.pm.set_home_activity(SYS, &ComponentName::new("com.other.launcher", "com.other.launcher.Home"), 0).unwrap();
    assert_eq!(e.pm.home_package(0).as_deref(), Some("com.other.launcher"));
    assert!(e.pm.set_home_activity(SYS, &ComponentName::new("com.other.launcher", "com.other.launcher.Nope"), 0).is_err());
    assert!(e.pm.set_home_activity(Caller::new(10050), &ComponentName::new("com.other.launcher", "com.other.launcher.Home"), 0).is_err());
    // no home configured and no role: no default
    let mut cfg = Config::default();
    cfg.home_package = None;
    e.reboot_with(cfg);
    e.boot();
    assert!(e.pm.get_home_activities(SYS, &mut cands, 0).is_none());
    assert_eq!(cands.len(), 2);
}

#[test]
fn launch_component_prefers_info_over_launcher_category() {
    let e = env_with(&[
        app("com.a").activity("com.a.Launch", true, &[IntentFilter::new().action(ACTION_MAIN).category(CATEGORY_LAUNCHER)]).build(),
        app("com.b").activity("com.b.Info", true, &[IntentFilter::new().action(ACTION_MAIN).category(CATEGORY_INFO)]).activity("com.b.Launch", true, &[IntentFilter::new().action(ACTION_MAIN).category(CATEGORY_LAUNCHER)]).build(),
        app("com.c").build(),
    ]);
    assert_eq!(e.pm.get_launch_component(SYS, "com.a", 0).unwrap().class, "com.a.Launch");
    assert_eq!(e.pm.get_launch_component(SYS, "com.b", 0).unwrap().class, "com.b.Info");
    assert!(e.pm.get_launch_component(SYS, "com.c", 0).is_none());
}

#[test]
fn activity_supports_intent() {
    let e = env_with(&[app("com.a").activity("com.a.A", true, &[view_filter(0)]).build()]);
    let c = ComponentName::new("com.a", "com.a.A");
    assert!(e.pm.activity_supports_intent(SYS, &c, &open_https(), None));
    assert!(!e.pm.activity_supports_intent(SYS, &c, &Intent::new("other"), None));
    assert!(!e.pm.activity_supports_intent(SYS, &ComponentName::new("com.a", "com.a.B"), &open_https(), None));
}

#[test]
fn selector_replaces_the_intent_for_resolution() {
    let e = env_with(&[app("com.a").activity("com.a.A", true, &[view_filter(0)]).build()]);
    let mut i = Intent::default();
    i.selector = Some(Box::new(open_https()));
    assert_eq!(e.pm.query_intent_activities(SYS, &i, None, 0, 0).len(), 1);
}

#[test]
fn the_chooser_is_the_platform_packages_resolve_activity() {
    // PackageManagerService.setPlatformPackage: the ResolverActivity runs in "system:ui" with the full ApplicationInfo of package
    // `android` (its data dir is /data/system) and the Material alert-dialog theme. The framework forks a process for it: a bare
    // ApplicationInfo died in `handleBindApplication` with setProcessDataDirectory(null) (stage 8).
    let e = env_with(&[
        app("android").build(),
        app("com.a").activity("com.a.A", true, &[view_filter(0)]).build(),
        app("com.b").activity("com.b.A", true, &[view_filter(0)]).build(),
    ]);
    let r = e.pm.resolve_intent(SYS, &open_https(), None, 0, 0).unwrap();
    assert!(r.is_resolver);
    let a = r.activity_info.expect("the chooser has an ActivityInfo");
    assert_eq!(a.c.process_name, "system:ui");
    assert_eq!(a.c.application_info.package_name, "android");
    assert_eq!(a.c.application_info.data_dir.as_deref(), Some("/data/system"));
    assert!(!a.c.application_info.source_dir.is_empty(), "the code of the process: framework-res.apk");
    assert_eq!(a.theme, 0x0103_0226);
    assert_eq!(a.launch_mode, 0);
    assert_eq!(a.document_launch_mode, 3);
    assert_eq!(a.resize_mode, 2);
    assert_eq!(a.c.flags & 0x1000, 0x1000, "FLAG_RELINQUISH_TASK_IDENTITY");
    // FLAG_HARDWARE_ACCELERATED is real Android's, and the software UI policy (RB_PM_SOFTWARE_UI=1) removes it like it does for every
    // other component (a hardware chooser window starts RenderThread -> EGL, which aborts in the GPU-less VM)
    assert_eq!(a.c.flags & 0x200 != 0, !software_ui_forced());
    assert!(a.c.exported && a.c.enabled);
}
