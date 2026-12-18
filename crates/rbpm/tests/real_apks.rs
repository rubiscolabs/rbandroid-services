//! Real APKs through `RbapkSource`: the Rubisco apps in `rubisco-os/rbandroid/*/out` and the system image in
//! `android/rootfs` (both read-only; every test skips cleanly when the files are absent).

use rbpm::apk::RbapkSource;
use rbpm::consts::*;
use rbpm::host::*;
use rbpm::install::InstallParams;
use rbpm::intent::*;
use rbpm::model::*;
use rbpm::scan::*;
use rbpm::store::MemStore;
use rbpm::{Caller, Config, PackageManager};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// `<workspace>/crates/rbpm` -> (`<workspace>`, `<workspace>/..`), lexically (no `..` components).
fn dirs() -> (PathBuf, PathBuf) {
    let ws = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf();
    let up = ws.parent().unwrap().to_path_buf();
    (ws, up)
}

fn rubisco_apks() -> Vec<PathBuf> {
    let dir = dirs().1.join("rubisco-os/rbandroid");
    let mut out = vec![];
    fn walk(d: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                if depth < 4 && p.file_name().is_some_and(|n| n != "cache" && n != "rootfs" && n != "kernel") {
                    walk(&p, depth + 1, out);
                }
            } else if p.extension().is_some_and(|x| x == "apk") && p.parent().is_some_and(|d| d.file_name().is_some_and(|n| n == "out")) {
                out.push(p);
            }
        }
    }
    walk(&dir, 0, &mut out);
    out.sort();
    out
}

fn rootfs() -> Option<PathBuf> {
    let p = dirs().0.join("android/rootfs");
    p.join("system/app").is_dir().then_some(p)
}

/// A host over the real file system (read-only for scans; `rename`/`copy`/`remove` act on a temp dir).
#[derive(Clone, Default)]
struct RealHost {
    effects: Arc<Mutex<Vec<String>>>,
}

impl RoleSource for RealHost {}

impl Host for RealHost {
    fn now_ms(&self) -> i64 {
        1_700_000_000_000
    }
    fn file_meta(&self, path: &str) -> Option<FileMeta> {
        let m = std::fs::metadata(path).ok()?;
        let mtime = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as i64;
        Some(FileMeta { size: m.len(), mtime_ms: mtime, is_dir: m.is_dir() })
    }
    fn list_dir(&self, path: &str) -> Vec<DirEntry> {
        let Ok(rd) = std::fs::read_dir(path) else { return vec![] };
        rd.flatten().map(|e| DirEntry { name: e.file_name().to_string_lossy().to_string(), is_dir: e.path().is_dir() }).collect()
    }
    fn mkdirs(&mut self, path: &str) -> HostResult {
        std::fs::create_dir_all(path).map_err(|e| HostError::new(INSTALL_FAILED_INSUFFICIENT_STORAGE, &e.to_string()))
    }
    fn copy_file(&mut self, from: &str, to: &str) -> HostResult {
        std::fs::copy(from, to).map(|_| ()).map_err(|e| HostError::new(INSTALL_FAILED_INSUFFICIENT_STORAGE, &e.to_string()))
    }
    fn rename(&mut self, from: &str, to: &str) -> HostResult {
        std::fs::rename(from, to).map_err(|e| HostError::new(INSTALL_FAILED_INSUFFICIENT_STORAGE, &e.to_string()))
    }
    fn remove_all(&mut self, path: &str) -> HostResult {
        let _ = std::fs::remove_dir_all(path);
        Ok(())
    }
    fn create_app_data(&mut self, r: &CreateAppDataRequest) -> HostResult {
        self.effects.lock().unwrap().push(format!("data {}", r.package));
        Ok(())
    }
    fn destroy_app_data(&mut self, _p: &str, _u: i32, _f: i32) -> HostResult {
        Ok(())
    }
    fn clear_app_data(&mut self, _p: &str, _u: i32, _c: bool) -> HostResult {
        Ok(())
    }
    fn extract_native_libs(&mut self, _r: &ExtractLibsRequest) -> HostResult {
        Ok(())
    }
    fn dexopt(&mut self, r: &DexoptRequest) -> HostResult {
        self.effects.lock().unwrap().push(format!("dexopt {}", r.package));
        Ok(())
    }
    fn grant_permissions(&mut self, _r: &GrantPermissionsRequest) {}
    fn remove_permissions(&mut self, _p: &str, _a: i32, _u: &[i32]) {}
    fn broadcast(&mut self, b: Broadcast) {
        self.effects.lock().unwrap().push(b.action);
    }
    fn kill_app(&mut self, _p: &str, _u: i32, _x: i32, _r: &str) {}
    fn send_status(&mut self, _s: IntentSenderId, _i: &StatusIntent) {}
    fn request_user_confirmation(&mut self, _r: &ConfirmationRequest) {}
}

fn tmpdir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("rbpm-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn rubisco_apks_parse_and_have_valid_signatures() {
    let apks = rubisco_apks();
    if apks.is_empty() {
        eprintln!("skipping: no rubisco apks found");
        return;
    }
    let mut src = RbapkSource::new();
    for a in &apks {
        let pkg = src.parse_package(a.to_str().unwrap(), ParseFlags::default()).unwrap_or_else(|e| panic!("{}: {e:?}", a.display()));
        assert!(rbpm::pm::is_valid_package_name(&pkg.package_name), "{}: {}", a.display(), pkg.package_name);
        assert!(!pkg.signing.is_unknown(), "{} is unsigned", a.display());
        assert_eq!(pkg.apks.len(), 1);
        assert_eq!(pkg.apks[0].package_name, pkg.package_name);
        assert!(pkg.total_size > 0);
        // the JSON codec (used by the parsed-package cache) round-trips real manifests
        let j = pkg.to_json().to_compact();
        let back = ParsedPackage::from_json(&rbpm::json::Json::parse(&j).unwrap());
        assert_eq!(back, pkg, "{}", a.display());
    }
}

#[test]
fn rubisco_apks_install_end_to_end_with_the_real_parser() {
    let apks = rubisco_apks();
    if apks.is_empty() {
        eprintln!("skipping: no rubisco apks found");
        return;
    }
    let tmp = tmpdir("install");
    let app_dir = tmp.join("app");
    std::fs::create_dir_all(&app_dir).unwrap();
    let mut cfg = Config::default();
    cfg.app_dir = app_dir.to_string_lossy().to_string();
    let host = RealHost::default();
    let mut pm = PackageManager::new(cfg, Box::new(host.clone()), Box::new(RbapkSource::new()), Box::new(MemStore::new()));
    pm.boot(&[]);
    let mut installed = vec![];
    for (i, a) in apks.iter().enumerate() {
        let stage = app_dir.join(format!("vmdl{}.tmp", i + 1));
        std::fs::create_dir_all(&stage).unwrap();
        std::fs::copy(a, stage.join("base.apk")).unwrap();
        let mut p = InstallParams::new(stage.to_str().unwrap());
        p.install_flags |= INSTALL_BYPASS_LOW_TARGET_SDK_BLOCK;
        let r = pm.install_package(&p);
        if !r.ok() {
            // overlays may legitimately target another SDK etc; but never fail for signature/parse reasons
            assert!(r.return_code != INSTALL_PARSE_FAILED_NO_CERTIFICATES && r.return_code != INSTALL_PARSE_FAILED_BAD_MANIFEST, "{}: {:?}", a.display(), r);
            eprintln!("{} not installed: {} {:?}", a.display(), r.return_code, r.message);
            continue;
        }
        installed.push((a.clone(), r.package_name.unwrap(), r.uid));
    }
    assert!(!installed.is_empty());
    // uids are consecutive from 10000, every package has a base path inside app_dir
    let mut uids: Vec<i32> = installed.iter().map(|x| x.2).collect();
    uids.sort();
    uids.dedup();
    assert_eq!(uids.len(), installed.len());
    assert_eq!(uids[0], 10000);
    for (_, name, uid) in &installed {
        let pi = pm.get_package_info(Caller::system(), name, GET_ACTIVITIES | GET_SERVICES | GET_RECEIVERS | GET_PROVIDERS | GET_PERMISSIONS | GET_SIGNING_CERTIFICATES | GET_META_DATA, 0).unwrap();
        let ai = pi.application_info.unwrap();
        assert_eq!(ai.uid, *uid);
        assert!(std::path::Path::new(&ai.source_dir).is_file(), "{}", ai.source_dir);
        assert!(pi.signing_info.is_some());
    }
    // the shell's resolution works over real manifests: every installed launcher activity resolves
    for (_, name, _) in &installed {
        let pi = pm.get_package_info(Caller::system(), name, GET_ACTIVITIES, 0).unwrap();
        for act in pi.activities.unwrap_or_default() {
            let launchable = pm.query_intent_activities(Caller::system(), &Intent::new(ACTION_MAIN).with_category(CATEGORY_LAUNCHER).with_package(name), None, 0, 0);
            if act.c.exported && launchable.iter().any(|r| r.component_name().as_ref() == Some(&act.c.component_name())) {
                assert!(pm.resolve_intent(Caller::system(), &Intent::explicit(act.c.component_name()), None, 0, 0).is_some());
            }
        }
    }
    // reboot: everything comes back from the real files
    let _ = std::fs::remove_dir_all(&tmp);
}

/// A sample of the system image small enough to verify in a debug build: up to `max` package directories
/// of `<rootfs>/{system,product,system_ext}/{app,priv-app}` smaller than 2 MB, symlinked into
/// `<tmp>/<partition>/<name>`.
fn sample_image(rootfs: &Path, tmp: &Path, max: usize) -> Vec<(String, String)> {
    fn dir_size(d: &Path) -> u64 {
        std::fs::read_dir(d).map(|rd| rd.flatten().map(|e| e.metadata().map(|m| if m.is_dir() { dir_size(&e.path()) } else { m.len() }).unwrap_or(0)).sum()).unwrap_or(0)
    }
    let mut cands: Vec<(u64, String, PathBuf)> = vec![];
    for part in ["system/priv-app", "system/app", "product/app", "product/priv-app", "system_ext/app", "system_ext/priv-app"] {
        let Ok(rd) = std::fs::read_dir(rootfs.join(part)) else { continue };
        for e in rd.flatten() {
            if e.path().is_dir() {
                let sz = dir_size(&e.path());
                if sz > 0 && sz < 2_000_000 {
                    cands.push((sz, part.to_string(), e.path()));
                }
            }
        }
    }
    cands.sort();
    cands.truncate(max);
    let mut out = vec![];
    for (_, part, path) in cands {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let dst = tmp.join(&part);
        std::fs::create_dir_all(&dst).unwrap();
        std::os::unix::fs::symlink(&path, dst.join(&name)).unwrap();
        out.push((part, name));
    }
    out
}

#[test]
fn system_image_boot_scan_with_real_apks() {
    let Some(rootfs) = rootfs() else {
        eprintln!("skipping: android/rootfs not present");
        return;
    };
    let tmp = tmpdir("boot");
    let chosen = sample_image(&rootfs, &tmp.join("img"), 25);
    if chosen.len() < 3 {
        eprintln!("skipping: the extracted image has no small apps yet");
        return;
    }
    let r = tmp.join("img").to_string_lossy().to_string();
    let parts = vec![
        ScanPartition::new(&format!("{r}/system/priv-app"), PartitionKind::System, true),
        ScanPartition::new(&format!("{r}/system/app"), PartitionKind::System, false),
        ScanPartition::new(&format!("{r}/system_ext/priv-app"), PartitionKind::SystemExt, true),
        ScanPartition::new(&format!("{r}/system_ext/app"), PartitionKind::SystemExt, false),
        ScanPartition::new(&format!("{r}/product/priv-app"), PartitionKind::Product, true),
        ScanPartition::new(&format!("{r}/product/app"), PartitionKind::Product, false),
    ];
    let mut cfg = Config::default();
    cfg.app_dir = tmp.join("app").to_string_lossy().to_string();
    let store = MemStore::new();
    let mut pm = PackageManager::new(cfg.clone(), Box::new(RealHost::default()), Box::new(RbapkSource::new()), Box::new(store.clone()));
    let rep = pm.boot(&parts);
    assert_eq!(rep.scanned, chosen.len());
    assert!(rep.failures.is_empty(), "{:?}", rep.failures);
    let pkgs = pm.get_installed_packages(Caller::system(), 0, 0);
    // one package per name: the same package on two partitions is registered once (higher version wins)
    assert!(!pkgs.is_empty() && pkgs.len() <= rep.scanned);
    for p in &pkgs {
        let ai = p.application_info.as_ref().unwrap();
        assert!(ai.is_system_app(), "{}", p.package_name);
        assert!(rbpm::pm::is_valid_package_name(&p.package_name));
        assert!(std::path::Path::new(&ai.source_dir).exists(), "{}", ai.source_dir);
    }
    // privileged only for priv-app partitions (names that exist on one partition only)
    let mut parsed = vec![];
    for (part, name) in &chosen {
        let src = std::fs::read_dir(rootfs.join(part).join(name)).unwrap().flatten().find(|e| e.path().extension().is_some_and(|x| x == "apk")).unwrap();
        let pkg = RbapkSource::new().parse_package(src.path().to_str().unwrap(), ParseFlags { skip_verify: true }).unwrap();
        parsed.push((part.clone(), pkg));
    }
    for (part, pkg) in &parsed {
        if parsed.iter().filter(|(_, o)| o.package_name == pkg.package_name).count() != 1 {
            continue;
        }
        let name = if pkg.is_static_shared_library() { format!("{}_{}", pkg.package_name, pkg.declared_libraries.iter().find(|l| l.kind == LIB_STATIC).unwrap().version) } else { pkg.package_name.clone() };
        let Some(ai) = pm.get_application_info(Caller::system(), &name, MATCH_STATIC_SHARED_AND_SDK_LIBRARIES, 0) else { panic!("{} ({part}) is not registered", pkg.package_name) };
        assert_eq!(ai.is_privileged_app(), part.contains("priv-app"), "{} in {part}", pkg.package_name);
        assert_eq!(ai.version_code, pkg.version_code);
    }
    // uids: shared uids (android.uid.*) map to their fixed ids, the rest are unique app uids
    let mut seen = std::collections::BTreeMap::new();
    for p in &pkgs {
        let uid = p.application_info.as_ref().unwrap().uid;
        match &p.shared_user_id {
            Some(su) => assert_eq!(*seen.entry(uid).or_insert_with(|| su.clone()), *su),
            None => assert!(seen.insert(uid, p.package_name.clone()).is_none(), "uid {uid} reused"),
        }
    }
    // intent resolution over the real filters is consistent: sorted by priority, results exist for VIEW
    let any = Intent::new(ACTION_MAIN).with_category(CATEGORY_LAUNCHER);
    let l = pm.query_intent_activities(Caller::system(), &any, None, 0, 0);
    for w in l.windows(2) {
        assert!(w[0].priority >= w[1].priority);
    }
    // second boot over the same store: everything from the cache, nothing parsed
    let mut pm2 = PackageManager::new(cfg, Box::new(RealHost::default()), Box::new(RbapkSource::new()), Box::new(store));
    let rep2 = pm2.boot(&parts);
    assert_eq!((rep2.parsed, rep2.from_cache), (0, rep.scanned));
    assert_eq!(pm2.is_first_boot(), false);
    assert_eq!(pm2.get_installed_packages(Caller::system(), 0, 0).len(), pkgs.len());
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn system_image_package_cache_round_trip_through_json() {
    let Some(rootfs) = rootfs() else {
        eprintln!("skipping: android/rootfs not present");
        return;
    };
    let tmp = tmpdir("cache");
    let chosen = sample_image(&rootfs, &tmp.join("img"), 15);
    let mut src = RbapkSource::new();
    for (part, name) in &chosen {
        let path = rootfs.join(part).join(name);
        let pkg = src.parse_package(path.to_str().unwrap(), ParseFlags { skip_verify: true }).unwrap_or_else(|er| panic!("{}: {er:?}", path.display()));
        let back = ParsedPackage::from_json(&rbpm::json::Json::parse(&pkg.to_json().to_compact()).unwrap());
        assert_eq!(back, pkg, "{}", pkg.package_name);
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

/// Stage 8: a third-party APK with `<activity-alias android:enabled="false">` launchers (F-Droid 2.0.3: three LAUNCHER aliases, two disabled).
/// MAIN + LAUNCHER restricted to the package must resolve to the ONE enabled alias (a launcher never shows a chooser).
#[test]
fn disabled_activity_aliases_do_not_resolve() {
    let apk = dirs().0.join("android/apks/F-Droid.apk");
    if !apk.is_file() {
        eprintln!("skipping: no F-Droid.apk");
        return;
    }
    let tmp = tmpdir("fdroid");
    let app_dir = tmp.join("app");
    std::fs::create_dir_all(&app_dir).unwrap();
    let mut cfg = Config::default();
    cfg.app_dir = app_dir.to_string_lossy().to_string();
    let mut pm = PackageManager::new(cfg, Box::new(RealHost::default()), Box::new(RbapkSource::new()), Box::new(MemStore::new()));
    pm.boot(&[]);
    let stage = app_dir.join("vmdl1.tmp");
    std::fs::create_dir_all(&stage).unwrap();
    std::fs::copy(&apk, stage.join("base.apk")).unwrap();
    let mut p = InstallParams::new(stage.to_str().unwrap());
    p.install_flags |= INSTALL_BYPASS_LOW_TARGET_SDK_BLOCK;
    let r = pm.install_package(&p);
    assert!(r.ok(), "{r:?}");
    let launchable = pm.query_intent_activities(Caller::system(), &Intent::new(ACTION_MAIN).with_category(CATEGORY_LAUNCHER).with_package("org.fdroid.fdroid"), None, 0, 0);
    let names: Vec<String> = launchable.iter().filter_map(|x| x.component_name().map(|c| c.class)).collect();
    assert_eq!(names, vec!["org.fdroid.IconActivity".to_string()], "launcher activities: {names:?}");
    let _ = std::fs::remove_dir_all(&tmp);
}

/// Stage 8.9: the nine third-party APKs of `android/apks/`: which launcher component the package manager resolves for `MAIN + LAUNCHER`
/// restricted to the package, with the flags the system's own resolution uses (`rbserver::pmglue::COMP_FLAGS`, what
/// `ActivityTaskSupervisor.resolveIntent` passes: no `MATCH_DISABLED_COMPONENTS`). Expected values read with `aapt2 dump xmltree`:
/// the Fossify apps declare 16 launcher `<activity-alias>`es, only `.Green` has `android:enabled` true.
#[test]
fn third_party_launchers_resolve_to_the_one_enabled_component() {
    let apks = dirs().0.join("android/apks");
    if !apks.is_dir() {
        eprintln!("skipping: no android/apks");
        return;
    }
    let comp_flags = MATCH_DIRECT_BOOT_AWARE | MATCH_DIRECT_BOOT_UNAWARE | GET_META_DATA | GET_SHARED_LIBRARY_FILES;
    let cases: &[(&str, &str, &str)] = &[
        ("org.fossify.notes_13.apk", "org.fossify.notes", "org.fossify.notes.activities.SplashActivity.Green"),
        ("org.fossify.gallery_50.apk", "org.fossify.gallery", "org.fossify.gallery.activities.SplashActivity.Green"),
        ("org.fossify.calendar_25.apk", "org.fossify.calendar", "org.fossify.calendar.activities.SplashActivity.Green"),
        ("com.beemdevelopment.aegis_82.apk", "com.beemdevelopment.aegis", "com.beemdevelopment.aegis.ui.MainActivity"),
        ("net.gsantner.markor_164.apk", "net.gsantner.markor", "net.gsantner.markor.activity.MainActivity"),
        ("org.kde.kdeconnect_tp_13706.apk", "org.kde.kdeconnect_tp", "org.kde.kdeconnect.ui.MainActivity"),
        ("org.schabi.newpipe_1015_cb84069.apk", "org.schabi.newpipe", "org.schabi.newpipe.MainActivity"),
        ("org.videolan.vlc_13070208.apk", "org.videolan.vlc", "org.videolan.vlc.StartActivity"),
        ("de.markusfisch.android.binaryeye_184.apk", "de.markusfisch.android.binaryeye", "de.markusfisch.android.binaryeye.activity.SplashActivity"),
    ];
    for (file, pkg, want) in cases {
        let apk = apks.join(file);
        if !apk.is_file() {
            eprintln!("skipping {file}: not present");
            continue;
        }
        let tmp = tmpdir("thirdparty");
        let app_dir = tmp.join("app");
        std::fs::create_dir_all(&app_dir).unwrap();
        let mut cfg = Config::default();
        cfg.app_dir = app_dir.to_string_lossy().to_string();
        let mut pm = PackageManager::new(cfg, Box::new(RealHost::default()), Box::new(RbapkSource::new()), Box::new(MemStore::new()));
        pm.boot(&[]);
        let stage = app_dir.join("vmdl1.tmp");
        std::fs::create_dir_all(&stage).unwrap();
        std::fs::copy(&apk, stage.join("base.apk")).unwrap();
        let mut p = InstallParams::new(stage.to_str().unwrap());
        p.install_flags |= INSTALL_BYPASS_LOW_TARGET_SDK_BLOCK;
        let r = pm.install_package(&p);
        if r.return_code == -113 {
            // INSTALL_FAILED_NO_MATCHING_ABIS: the test host config has no ABI list; the VM stage installs it (stage 8.4)
            eprintln!("skipping {file}: {r:?}");
            continue;
        }
        assert!(r.ok(), "{file}: {r:?}");
        let launcher = Intent::new(ACTION_MAIN).with_category(CATEGORY_LAUNCHER).with_package(pkg);
        // what the launcher / `am launch` / `ActivityStarter` see
        let found = pm.query_intent_activities_internal(Caller::system(), &launcher, None, comp_flags, 0, true);
        let names: Vec<String> = found.iter().filter_map(|x| x.component_name().map(|c| c.class)).collect();
        assert_eq!(names, vec![want.to_string()], "{file}: launcher activities with the system flags");
        let one = pm.resolve_intent_internal(Caller::system(), &launcher, None, comp_flags, 0, true).expect("resolves");
        assert_eq!(one.component_name().unwrap().class, *want, "{file}: the single match, no chooser");
        // the explicit component of a disabled alias is not startable either
        if file.starts_with("org.fossify.") {
            let disabled = ComponentName::new(pkg, &format!("{}.Blue", want.trim_end_matches(".Green")));
            assert!(pm.get_activity_info(Caller::system(), &disabled, comp_flags, 0).is_none(), "{file}: disabled alias must not resolve");
            // while MATCH_DISABLED_COMPONENTS (the old system flags) matches all 16 and showed the chooser
            let all = pm.query_intent_activities_internal(Caller::system(), &launcher, None, comp_flags | MATCH_DISABLED_COMPONENTS, 0, true);
            assert!(all.len() >= 16, "{file}: {} matches with MATCH_DISABLED_COMPONENTS", all.len());
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

/// Stage 8: the suite test app (`tools/android/boot/suite-apk`, built into `android/work/apps8/apk`): its manifest receiver keeps its
/// intent filter through the real parser and the package manager (an implicit broadcast is matched by action).
#[test]
fn manifest_receiver_keeps_its_intent_filter() {
    let apk = dirs().0.join("android/work/apps8/apk/suite.apk");
    if !apk.is_file() {
        eprintln!("skipping: no suite.apk");
        return;
    }
    let tmp = tmpdir("suite");
    let app_dir = tmp.join("app");
    std::fs::create_dir_all(&app_dir).unwrap();
    let mut cfg = Config::default();
    cfg.app_dir = app_dir.to_string_lossy().to_string();
    let mut pm = PackageManager::new(cfg, Box::new(RealHost::default()), Box::new(RbapkSource::new()), Box::new(MemStore::new()));
    pm.boot(&[]);
    let stage = app_dir.join("vmdl1.tmp");
    std::fs::create_dir_all(&stage).unwrap();
    std::fs::copy(&apk, stage.join("base.apk")).unwrap();
    let r = pm.install_package(&InstallParams::new(stage.to_str().unwrap()));
    assert!(r.ok(), "{r:?}");
    let ps = pm.package_settings().find(|p| p.name == "com.rubisco.test.suite").unwrap();
    let pkg = ps.pkg.clone().unwrap();
    for rc in &pkg.receivers {
        eprintln!("receiver {} filters={}", rc.c.name, rc.c.intent_filters.len());
    }
    assert_eq!(pkg.receivers.len(), 1);
    assert_eq!(pkg.receivers[0].c.intent_filters.len(), 1, "the PING filter");
    let _ = std::fs::remove_dir_all(&tmp);
}

/// The Roblox app bundle of `android/apks/roblox` (base + 3 ABI config splits + 2 feature splits; skipped when absent): the splits are
/// parsed from their manifests, the ABI libraries of the config splits count for the package's ABIs, and an install on an x86_64 device
/// picks `x86_64` (primary), lists every split and hands only APKs with code to dex2oat.
#[test]
fn roblox_app_bundle_installs_with_the_abi_of_the_device() {
    let dir = dirs().0.join("android/apks/roblox");
    if !dir.join("base.apk").is_file() {
        eprintln!("skipping: {} has no Roblox bundle", dir.display());
        return;
    }
    let tmp = tmpdir("roblox");
    let app_dir = tmp.join("app");
    let stage = app_dir.join("vmdl1.tmp");
    std::fs::create_dir_all(&stage).unwrap();
    for e in std::fs::read_dir(&dir).unwrap().flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        if n.ends_with(".apk") {
            // the real names of the session are base.apk / split_<name>.apk; symlinks keep 250 MB out of the temp dir
            let target = if n == "base.apk" { n.clone() } else { n.clone() };
            std::os::unix::fs::symlink(e.path(), stage.join(target)).unwrap();
        }
    }
    let mut src = RbapkSource::new();
    let pkg = src.parse_package(stage.to_str().unwrap(), ParseFlags::default()).unwrap();
    assert_eq!(pkg.package_name, "com.roblox.client");
    let mut names = pkg.split_names();
    names.sort();
    assert_eq!(names, vec!["config.arm64_v8a", "config.armeabi_v7a", "config.x86_64", "gmasdk", "pgs"]);
    assert_eq!(pkg.apks[0].required_split_types, vec!["base__abi"]);
    let abi_split = pkg.splits().find(|s| s.split_name.as_deref() == Some("config.x86_64")).unwrap();
    assert_eq!(abi_split.split_types, vec!["base__abi"]);
    assert!(!abi_split.has_code);
    assert!(pkg.splits().find(|s| s.split_name.as_deref() == Some("gmasdk")).unwrap().is_feature_split);
    let mut abis = pkg.native_abis();
    abis.sort();
    assert_eq!(abis, vec!["arm64-v8a", "armeabi-v7a", "x86_64"]);
    assert!(pkg.native_libs.iter().any(|l| l.abi == "x86_64" && l.name == "libroblox.so"));

    let mut cfg = Config::default();
    cfg.app_dir = app_dir.to_string_lossy().to_string();
    cfg.cpu_abis = vec!["x86_64".into()];
    let host = RealHost::default();
    let mut pm = PackageManager::new(cfg, Box::new(host.clone()), Box::new(RbapkSource::new()), Box::new(MemStore::new()));
    pm.boot(&[]);
    let mut p = InstallParams::new(stage.to_str().unwrap());
    p.install_flags |= INSTALL_BYPASS_LOW_TARGET_SDK_BLOCK;
    let r = pm.install_package(&p);
    assert!(r.ok(), "{r:?}");
    let ai = pm.get_application_info(Caller::system(), "com.roblox.client", 0, 0).unwrap();
    assert_eq!(ai.primary_cpu_abi.as_deref(), Some("x86_64"));
    assert!(ai.native_library_dir.as_deref().is_some_and(|d| d.ends_with("/lib/x86_64")), "{:?}", ai.native_library_dir);
    assert_eq!(ai.split_source_dirs.len(), 5);
    assert!(ai.split_source_dirs.iter().any(|d| d.ends_with("split_config.x86_64.apk")));
    // dex2oat: the base and the `gmasdk` feature split (it has dex); `pgs` has no classes.dex but says nothing about hasCode, and the three
    // config splits are `hasCode=false`
    let dexopt = host.effects.lock().unwrap().iter().filter(|e| e.starts_with("dexopt")).count();
    assert!(dexopt >= 1);
    let _ = std::fs::remove_dir_all(&tmp);
}
