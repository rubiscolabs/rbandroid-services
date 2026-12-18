use super::*;
use std::collections::BTreeMap;

fn prov(name: &str, default: bool, sigs: &[&[u8]]) -> ProviderInfo {
    ProviderInfo { package_name: name.into(), description: name.into(), available_by_default: default, is_fallback: false, signatures: sigs.iter().map(|s| s.to_vec()).collect() }
}

fn pkg(name: &str, version: i64) -> Pkg {
    Pkg { package_name: name.into(), version_code: version, version_name: format!("v{version}"), target_sdk: 35, is_system: true, signatures: vec![b"cert".to_vec()], webview_library: Some("libwebview.so".into()) }
}

#[derive(Default)]
struct Fake {
    providers: Mutex<Vec<ProviderInfo>>,
    packages: Mutex<BTreeMap<String, Pkg>>,
    users: Mutex<BTreeMap<String, Vec<UserState>>>,
    factory: Mutex<BTreeMap<String, i64>>,
    choice: Mutex<Option<String>>,
    debuggable: Mutex<bool>,
    log: Mutex<Vec<String>>,
    /// how many creators each provider change starts
    relros: Mutex<u32>,
}

impl Fake {
    fn new(providers: Vec<ProviderInfo>) -> Arc<Fake> {
        let f = Fake { providers: Mutex::new(providers), relros: Mutex::new(1), ..Default::default() };
        Arc::new(f)
    }
    fn add(&self, p: Pkg) {
        self.users.lock().unwrap().insert(p.package_name.clone(), vec![UserState { installed: true, enabled: true }]);
        self.factory.lock().unwrap().insert(p.package_name.clone(), p.version_code);
        self.packages.lock().unwrap().insert(p.package_name.clone(), p);
    }
    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

impl Env for Fake {
    fn providers(&self) -> Vec<ProviderInfo> {
        self.providers.lock().unwrap().clone()
    }
    fn package(&self, p: &ProviderInfo) -> Option<Pkg> {
        self.packages.lock().unwrap().get(&p.package_name).cloned()
    }
    fn package_users(&self, p: &ProviderInfo) -> Vec<UserState> {
        self.users.lock().unwrap().get(&p.package_name).cloned().unwrap_or_else(|| vec![UserState { installed: false, enabled: false }])
    }
    fn factory_version(&self, package: &str) -> Option<i64> {
        self.factory.lock().unwrap().get(package).copied()
    }
    fn user_choice(&self) -> Option<String> {
        self.choice.lock().unwrap().clone()
    }
    fn set_user_choice(&self, package: &str) {
        self.log.lock().unwrap().push(format!("choice {package}"));
        *self.choice.lock().unwrap() = Some(package.into());
    }
    fn debuggable(&self) -> bool {
        *self.debuggable.lock().unwrap()
    }
    fn kill_dependents(&self, package: &str) {
        self.log.lock().unwrap().push(format!("kill {package}"));
    }
    fn install_existing_all_users(&self, package: &str) {
        self.log.lock().unwrap().push(format!("install {package}"));
    }
    fn enable_all_users(&self, package: &str, enable: bool) {
        self.log.lock().unwrap().push(format!("enable {package} {enable}"));
    }
    fn provider_changed(&self, package: &Pkg) -> u32 {
        self.log.lock().unwrap().push(format!("relro {}", package.package_name));
        *self.relros.lock().unwrap()
    }
    fn ensure_zygote(&self) {
        self.log.lock().unwrap().push("zygote".into());
    }
}

fn fast(f: &Arc<Fake>) -> Arc<Updater> {
    Updater::with_wait_timeout(f.clone(), Duration::from_millis(60)).unwrap()
}

#[test]
fn needs_a_default_provider() {
    assert!(Updater::new(Fake::new(vec![prov("a", false, &[])])).is_err());
}

#[test]
fn boot_prepares_the_default_and_waits_for_the_relro() {
    let f = Fake::new(vec![prov("com.google.android.webview", true, &[]), prov("com.android.chrome", false, &[])]);
    f.add(pkg("com.google.android.webview", 699813538));
    let u = fast(&f);
    // nothing prepared yet: the apps are told no WebView is installed
    assert_eq!(u.wait_and_get().status, STATUS_FAILED_LISTING_WEBVIEW_PACKAGES);
    u.prepare_in_system_server();
    // one creator started, none finished: the wait times out and says so, with the package
    let r = u.wait_and_get();
    assert_eq!(r.status, STATUS_FAILED_WAITING_FOR_RELRO);
    assert_eq!(r.package.unwrap().package_name, "com.google.android.webview");
    u.notify_relro_creation_completed();
    let r = u.wait_and_get();
    assert_eq!(r.status, STATUS_SUCCESS);
    assert_eq!(r.package.unwrap().version_code, 699813538);
    assert!(f.log().contains(&"relro com.google.android.webview".to_string()));
}

#[test]
fn a_waiting_app_is_woken_by_the_last_relro_creator() {
    let f = Fake::new(vec![prov("w", true, &[])]);
    f.add(pkg("w", 100_000_00));
    *f.relros.lock().unwrap() = 2; // 32 + 64 bit
    let u = Updater::with_wait_timeout(f.clone(), Duration::from_secs(5)).unwrap();
    u.prepare_in_system_server();
    let waiter = { let u = u.clone(); std::thread::spawn(move || u.wait_and_get()) };
    std::thread::sleep(Duration::from_millis(30));
    u.notify_relro_creation_completed();
    std::thread::sleep(Duration::from_millis(30));
    assert!(!waiter.is_finished(), "one of two creators is not enough");
    u.notify_relro_creation_completed();
    assert_eq!(waiter.join().unwrap().status, STATUS_SUCCESS);
}

#[test]
fn zygote_is_started_after_the_relro_creation() {
    let f = Fake::new(vec![prov("w", true, &[])]);
    f.add(pkg("w", 1_000_000));
    let u = Updater::with_wait_timeout(f.clone(), Duration::from_secs(5)).unwrap();
    u.prepare_in_system_server();
    std::thread::sleep(Duration::from_millis(50));
    assert!(!f.log().contains(&"zygote".to_string()));
    u.notify_relro_creation_completed();
    for _ in 0..100 {
        if f.log().contains(&"zygote".to_string()) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("zygote not started: {:?}", f.log());
}

#[test]
fn validity_rules() {
    let f = Fake::new(vec![prov("a", true, &[b"good"]), prov("b", false, &[b"good"])]);
    f.add(pkg("a", 1_000_000));
    let u = fast(&f);
    let a = prov("a", true, &[b"good"]);
    let mut p = pkg("a", 1_000_000);
    assert_eq!(u.validity(&a, &p), Validity::Ok);
    p.target_sdk = 32;
    assert_eq!(u.validity(&a, &p), Validity::IncorrectSdkVersion);
    p.target_sdk = 35;
    p.webview_library = None;
    assert_eq!(u.validity(&a, &p), Validity::NoLibraryFlag);
    p.webview_library = Some("l.so".into());
    // the Chromium branch (version / 100000) must not drop below the factory one
    p.version_code = 900_000;
    assert_eq!(u.validity(&a, &p), Validity::IncorrectVersionCode);
    p.version_code = 1_099_999;
    assert_eq!(u.validity(&a, &p), Validity::Ok, "same branch, other patch");
    // signatures: system apps pass, others need exactly one configured certificate
    p.is_system = false;
    assert_eq!(u.validity(&a, &p), Validity::IncorrectSignature);
    p.signatures = vec![b"good".to_vec()];
    assert_eq!(u.validity(&a, &p), Validity::Ok);
    p.signatures = vec![b"good".to_vec(), b"good".to_vec()];
    assert_eq!(u.validity(&a, &p), Validity::IncorrectSignature, "several signatures are not supported");
    // debuggable builds check neither the signature nor the version
    *f.debuggable.lock().unwrap() = true;
    p.signatures = vec![b"evil".to_vec()];
    p.version_code = 1;
    assert_eq!(u.validity(&a, &p), Validity::Ok);
}

#[test]
fn the_users_choice_wins_when_valid_and_enabled_for_everybody() {
    let f = Fake::new(vec![prov("def", true, &[]), prov("alt", false, &[])]);
    f.add(pkg("def", 2_000_000));
    f.add(pkg("alt", 2_000_000));
    *f.choice.lock().unwrap() = Some("alt".into());
    let u = fast(&f);
    u.prepare_in_system_server();
    assert_eq!(u.current_package().unwrap().package_name, "alt");
    // disabled for one user: back to the default
    f.users.lock().unwrap().insert("alt".into(), vec![UserState { installed: true, enabled: true }, UserState { installed: true, enabled: false }]);
    u.notify_relro_creation_completed();
    u.package_state_changed("alt");
    assert_eq!(u.current_package().unwrap().package_name, "def");
    assert!(f.log().contains(&"kill alt".to_string()) || f.log().contains(&"relro def".to_string()));
}

#[test]
fn an_unused_choice_is_not_kept_across_boots() {
    let f = Fake::new(vec![prov("def", true, &[]), prov("alt", false, &[])]);
    f.add(pkg("def", 2_000_000));
    *f.choice.lock().unwrap() = Some("alt".into()); // not installed
    let u = fast(&f);
    u.prepare_in_system_server();
    assert_eq!(f.user_choice().as_deref(), Some("def"));
}

#[test]
fn missing_default_provider_is_repaired_once() {
    let f = Fake::new(vec![prov("def", true, &[])]);
    let u = fast(&f);
    u.prepare_in_system_server();
    assert!(u.current_package().is_none());
    assert_eq!(u.wait_and_get().status, STATUS_FAILED_LISTING_WEBVIEW_PACKAGES);
    assert_eq!(f.log(), vec!["install def".to_string(), "enable def true".to_string()]);
    // a second failure does not repair again
    u.package_state_changed("def");
    assert_eq!(f.log().len(), 2);
    // the package shows up (the repair worked): the provider is chosen
    f.add(pkg("def", 3_000_000));
    u.package_state_changed("def");
    assert_eq!(u.current_package().unwrap().package_name, "def");
}

#[test]
fn replacing_the_provider_prepares_again_and_kills_nobody_extra() {
    let f = Fake::new(vec![prov("def", true, &[])]);
    f.add(pkg("def", 5_000_000));
    let u = fast(&f);
    u.prepare_in_system_server();
    u.notify_relro_creation_completed();
    f.packages.lock().unwrap().insert("def".into(), pkg("def", 5_000_100));
    u.package_state_changed("def");
    assert_eq!(u.current_package().unwrap().version_code, 5_000_100);
    assert_eq!(f.log().iter().filter(|l| l.starts_with("relro")).count(), 2);
    // the old package was the changed one: the framework kills its dependents itself
    assert!(!f.log().iter().any(|l| l.starts_with("kill")));
}

#[test]
fn a_change_during_the_relro_creation_is_redone_afterwards() {
    let f = Fake::new(vec![prov("def", true, &[])]);
    f.add(pkg("def", 5_000_000));
    let u = fast(&f);
    u.prepare_in_system_server();
    f.packages.lock().unwrap().insert("def".into(), pkg("def", 5_000_100));
    u.package_state_changed("def"); // creator still running: only marked dirty
    assert_eq!(f.log().iter().filter(|l| l.starts_with("relro")).count(), 1);
    assert_eq!(u.wait_and_get().status, STATUS_FAILED_WAITING_FOR_RELRO);
    u.notify_relro_creation_completed(); // the first one ends: the second round starts
    assert_eq!(f.log().iter().filter(|l| l.starts_with("relro")).count(), 2);
    u.notify_relro_creation_completed();
    let r = u.wait_and_get();
    assert_eq!(r.status, STATUS_SUCCESS);
    assert_eq!(r.package.unwrap().version_code, 5_000_100);
}

#[test]
fn changing_the_provider_from_settings_kills_the_dependents_of_the_old_one() {
    let f = Fake::new(vec![prov("def", true, &[]), prov("alt", false, &[])]);
    f.add(pkg("def", 2_000_000));
    f.add(pkg("alt", 2_000_000));
    let u = fast(&f);
    u.prepare_in_system_server();
    u.notify_relro_creation_completed();
    assert_eq!(u.change_provider_and_setting("alt"), "alt");
    assert_eq!(f.user_choice().as_deref(), Some("alt"));
    assert!(f.log().contains(&"kill def".to_string()));
    // an unavailable package: the setting is kept, the answer is the package in use... none valid means ""
    assert_eq!(u.change_provider_and_setting("def"), "def");
}

#[test]
fn valid_packages_lists_only_valid_ones() {
    let f = Fake::new(vec![prov("def", true, &[]), prov("old", false, &[]), prov("gone", false, &[])]);
    f.add(pkg("def", 2_000_000));
    let mut old = pkg("old", 2_000_000);
    old.target_sdk = 30;
    f.add(old);
    let u = fast(&f);
    let names: Vec<_> = u.valid_packages().into_iter().map(|p| p.package_name).collect();
    assert_eq!(names, vec!["def"]);
    assert_eq!(u.all_packages().len(), 3);
    let d = u.dump();
    assert!(d.contains("Invalid package old") && d.contains("SDK version too low"));
    assert!(d.contains("gone is NOT installed."));
    assert!(d.contains("Valid package def"));
}
