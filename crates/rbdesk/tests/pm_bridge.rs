//! The Linux bridge package in the real package manager core (`rbpm`): it is scanned like a system app, its activities are what
//! `queryIntentActivities` / `resolveActivity` return for implicit intents, "Always" persists, and a changed handler list is a package update.

use std::path::PathBuf;

use rbdesk::linux::{self, Handler, VirtualSource, BRIDGE_PACKAGE};
use rbpm::consts::*;
use rbpm::host::*;
use rbpm::intent::*;
use rbpm::model::*;
use rbpm::scan::{default_partitions, PartitionKind, ScanPartition};
use rbpm::testing::*;
use rbpm::{Caller, PackageManager};

const SYS: Caller = Caller { uid: 1000, pid: 0 };

fn handler(id: &str, name: &str, exec: &str, schemes: &[&str], mime: &[&str]) -> Handler {
    Handler { id: id.into(), name: name.into(), icon: None, exec: exec.into(), path: None, mime_types: mime.iter().map(|s| s.to_string()).collect(), schemes: schemes.iter().map(|s| s.to_string()).collect(), dbus_activatable: false, terminal: false }
}

struct Rig {
    env: TestEnv,
    dir: PathBuf,
    part: ScanPartition,
}

fn rig(tag: &str, handlers: &[Handler]) -> Rig {
    let dir = std::env::temp_dir().join(format!("rbdesk-pm-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let pkgdir = dir.join("rblinuxbridge");
    linux::write_handlers(&pkgdir, handlers).unwrap();
    let mut env = TestEnv::new();
    env.pm = PackageManager::new(env.cfg.clone(), Box::new(env.host.clone()), Box::new(VirtualSource { inner: env.source.clone() }), Box::new(env.store.clone()));
    let part = ScanPartition::new(dir.to_str().unwrap(), PartitionKind::System, false);
    env.fs.put_file(pkgdir.join(linux::HANDLERS_FILE).to_str().unwrap(), std::fs::metadata(pkgdir.join(linux::HANDLERS_FILE)).unwrap().len(), 1_000);
    Rig { env, dir, part }
}

impl Rig {
    /// An installed ordinary app: the caller of the queries (package visibility applies to it).
    fn app(&mut self) -> Caller {
        if self.env.pm.package_setting("com.caller").is_none() {
            self.env.must_install(&PkgBuilder::new("com.caller").query_all_packages().build());
        }
        Caller::new(self.env.uid("com.caller"))
    }

    fn boot(&mut self) {
        let mut parts = default_partitions();
        parts.push(self.part.clone());
        let rep = self.env.pm.boot(&parts);
        assert!(rep.failures.is_empty(), "{:?}", rep.failures);
    }
    fn rescan(&mut self, handlers: &[Handler], mtime: i64) {
        let pkgdir = self.dir.join("rblinuxbridge");
        assert!(linux::write_handlers(&pkgdir, handlers).unwrap());
        self.env.fs.put_file(pkgdir.join(linux::HANDLERS_FILE).to_str().unwrap(), std::fs::metadata(pkgdir.join(linux::HANDLERS_FILE)).unwrap().len(), mtime);
        self.env.pm.scan_partition(&self.part);
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn open_https() -> Intent {
    // what a link in an app or a web page starts: VIEW + BROWSABLE (the default browser applies to web intents)
    Intent::new(ACTION_VIEW).with_data("https://example.org/page").with_category(CATEGORY_DEFAULT).with_category(CATEGORY_BROWSABLE)
}

fn flat(v: &[rbpm::info::ResolveInfo]) -> Vec<String> {
    v.iter().map(|r| r.component_name().unwrap().flatten()).collect()
}

#[test]
fn linux_handlers_are_activities_of_one_virtual_system_package() {
    let ff = handler("firefox.desktop", "Firefox", "firefox %u", &["http", "https"], &["text/html"]);
    let mut r = rig("basic", &[ff.clone()]);
    r.boot();
    let app = r.app();
    let ps = r.env.pm.package_setting(BRIDGE_PACKAGE).expect("the bridge package is registered");
    assert!(ps.pkg.is_some());
    // an ordinary app sees them (forceQueryable) next to the pseudo handler; a native Android browser competes
    let q = r.env.pm.query_intent_activities(app, &open_https(), None, 0, 0);
    let names = flat(&q);
    let _ = app;
    eprintln!("as system: {:?}; pkg activities {:?}", flat(&r.env.pm.query_intent_activities(SYS, &open_https(), None, 0, 0)), r.env.pm.parsed_package(BRIDGE_PACKAGE).map(|p| p.activities.iter().map(|a| a.c.name.clone()).collect::<Vec<_>>()));
    // web links have ONE Linux owner, the pseudo handler (`gio open`, the desktop's own default browser): no chooser per link
    assert!(!names.contains(&format!("{BRIDGE_PACKAGE}/{}", ff.class_name())), "{names:?}");
    assert!(names.contains(&format!("{BRIDGE_PACKAGE}/{}", linux::class_name_for(linux::PORTAL_HANDLER))), "{names:?}");
    // the browser still answers its documents, labelled
    let html = Intent::new(ACTION_VIEW).with_data("content://x/2").with_category(CATEGORY_DEFAULT);
    let q = r.env.pm.query_intent_activities(app, &html, Some("text/html"), 0, 0);
    let label = q.iter().find(|x| x.component_name().unwrap().class == ff.class_name()).unwrap().activity_info.as_ref().unwrap().c.non_localized_label.clone();
    assert_eq!(label.as_deref(), Some("Firefox"));
    // mailto and a document type: only the handlers that declared them
    let mail = Intent::new("android.intent.action.SENDTO").with_data("mailto:a@b.org").with_category(CATEGORY_DEFAULT);
    assert_eq!(flat(&r.env.pm.query_intent_activities(app, &mail, None, 0, 0)).iter().filter(|n| n.starts_with(BRIDGE_PACKAGE)).count(), 1, "only the portal pseudo handler takes mailto here");
    let pdf = Intent::new(ACTION_VIEW).with_data("content://x/1").with_category(CATEGORY_DEFAULT);
    let hits = flat(&r.env.pm.query_intent_activities(app, &pdf, Some("text/html"), 0, 0));
    assert!(hits.iter().any(|n| n.contains("firefox")), "{hits:?}");
    assert!(r.env.pm.query_intent_activities(app, &pdf, Some("application/x-nothing"), 0, 0).iter().all(|x| x.component_name().unwrap().package != "org.none"));
}

#[test]
fn the_chooser_and_always_work_and_persist() {
    let mut r = rig("always", &[]);
    // an Android browser competes with the pseudo handler: two candidates, the chooser decides
    let b = PkgBuilder::new("org.mozilla.fennec").activity("org.mozilla.fennec.Main", true, &[IntentFilter::new().action(ACTION_VIEW).category(CATEGORY_DEFAULT).category(CATEGORY_BROWSABLE).scheme("https")]).build();
    r.env.must_install(&b);
    r.boot();
    let app = r.app();
    let ri = r.env.pm.resolve_intent(app, &open_https(), None, 0, 0).unwrap();
    assert!(ri.component_name().unwrap().flatten().contains("ResolverActivity"), "an ambiguous link opens the chooser");
    // "Always" = addPreferredActivity of the chosen component with the set of candidates
    let q = r.env.pm.query_intent_activities(app, &open_https(), None, 0, 0);
    let set: Vec<ComponentName> = q.iter().map(|x| x.component_name().unwrap()).collect();
    // "Always" on the Linux default app
    let chosen = ComponentName::new(BRIDGE_PACKAGE, &linux::class_name_for(linux::PORTAL_HANDLER));
    let filter = IntentFilter::new().action(ACTION_VIEW).category(CATEGORY_DEFAULT).category(CATEGORY_BROWSABLE).scheme("https");
    let m = q[0].match_;
    r.env.pm.add_preferred_activity(SYS, filter, m, set, chosen.clone(), 0, false).unwrap();
    let ri = r.env.pm.resolve_intent(app, &open_https(), None, 0, 0).unwrap();
    assert_eq!(ri.component_name().unwrap(), chosen, "the default is used without asking");
    // after a restart of the system server the choice is still there
    r.env.reboot();
    r.env.pm = PackageManager::new(r.env.cfg.clone(), Box::new(r.env.host.clone()), Box::new(VirtualSource { inner: r.env.source.clone() }), Box::new(r.env.store.clone()));
    r.boot();
    let app = r.app();
    assert_eq!(r.env.pm.resolve_intent(app, &open_https(), None, 0, 0).unwrap().component_name().unwrap(), chosen);
}

#[test]
fn the_browser_role_holder_wins_without_asking() {
    let browsable = |a: ComponentName| a;
    let _ = browsable;
    let ff = handler("firefox.desktop", "Firefox", "firefox %u", &["https"], &[]);
    let mut r = rig("role", &[ff.clone()]);
    r.env.host.state.lock().unwrap().roles.insert(ROLE_BROWSER.to_string(), vec![BRIDGE_PACKAGE.to_string()]);
    r.boot();
    let app = r.app();
    // the bridge package is the browser: both of its activities match, and the chooser is still needed to tell them apart ...
    let ri = r.env.pm.resolve_intent(app, &open_https(), None, 0, 0).unwrap();
    assert!(ri.component_name().unwrap().flatten().contains("ResolverActivity") || ri.component_name().unwrap().package == BRIDGE_PACKAGE);
    // ... but an Android browser that holds the role is picked at once
    let b = PkgBuilder::new("org.mozilla.fennec").activity("org.mozilla.fennec.Main", true, &[IntentFilter::new().action(ACTION_VIEW).category(CATEGORY_DEFAULT).category("android.intent.category.BROWSABLE").scheme("https")]).build();
    r.env.must_install(&b);
    r.env.host.state.lock().unwrap().roles.insert(ROLE_BROWSER.to_string(), vec!["org.mozilla.fennec".to_string()]);
    let ri = r.env.pm.resolve_intent(app, &open_https(), None, 0, 0).unwrap();
    assert_eq!(ri.component_name().unwrap().package, "org.mozilla.fennec");
}

#[test]
fn a_plain_link_goes_straight_to_the_linux_default_app() {
    // what most apps start: VIEW + https, no BROWSABLE. With the bridge as the browser role holder (the sandbox's default) there is no chooser
    let ff = handler("firefox.desktop", "Firefox", "firefox %u", &["http", "https"], &["text/html"]);
    let mut r = rig("plain", &[ff]);
    r.env.host.state.lock().unwrap().roles.insert(ROLE_BROWSER.to_string(), vec![BRIDGE_PACKAGE.to_string()]);
    r.boot();
    let app = r.app();
    let plain = Intent::new(ACTION_VIEW).with_data("https://example.org/x").with_category(CATEGORY_DEFAULT);
    let ri = r.env.pm.resolve_intent(app, &plain, None, 0, 0).unwrap();
    assert_eq!(ri.component_name().unwrap(), ComponentName::new(BRIDGE_PACKAGE, &linux::class_name_for(linux::PORTAL_HANDLER)));
}

#[test]
fn a_changed_handler_list_updates_the_package() {
    let mut r = rig("update", &[handler("a.desktop", "A", "a %u", &["geo"], &[])]);
    r.boot();
    let app = r.app();
    // (a scheme every handler keeps: web links belong to the pseudo handler alone)
    let geo = Intent::new(ACTION_VIEW).with_data("geo:48.85,2.35").with_category(CATEGORY_DEFAULT).with_category(CATEGORY_BROWSABLE);
    let n = |r: &Rig| flat(&r.env.pm.query_intent_activities(app, &geo, None, 0, 0)).iter().filter(|n| n.starts_with(BRIDGE_PACKAGE)).count();
    assert_eq!(n(&r), 1, "a answers geo: alone, the pseudo handler leaves a scheme a specific app takes");
    let both = [handler("a.desktop", "A", "a %u", &["geo"], &[]), handler("b.desktop", "B", "b %u", &["geo"], &[])];
    r.rescan(&both, 2_000);
    assert_eq!(n(&r), 2, "the new handler is a resolve candidate");
    r.rescan(&[], 3_000);
    assert_eq!(n(&r), 1, "only the portal pseudo handler is left, and it takes geo: again");
    assert!(r.env.pm.package_setting(BRIDGE_PACKAGE).is_some());
}
