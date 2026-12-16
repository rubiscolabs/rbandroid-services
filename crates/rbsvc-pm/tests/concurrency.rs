//! Locking: the lock is held by the core for a whole install, the effects are delivered after it is released.

mod common;
use common::*;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rbpm::host::Broadcast;
use rbsvc_pm::client::PmClient;
use rbsvc_pm::fakes::*;
use rbsvc_pm::install::{boot_partitions, default_config};
use rbsvc_pm::traits::BroadcastSink;
use rbsvc_pm::{Deps, PmService};

/// A sink that behaves like the activity manager answering `PACKAGE_ADDED`: it queries the package manager from inside
/// `broadcast`. With effects delivered under the package manager lock this would deadlock.
struct Reentrant {
    pm: Mutex<Option<PmClient>>,
    saw: Mutex<Vec<(String, bool)>>,
}

impl BroadcastSink for Reentrant {
    fn broadcast(&self, b: &Broadcast) {
        if let (Some(pkg), Some(pm)) = (&b.data_package, self.pm.lock().unwrap().clone()) {
            let found = rbbinder::with_calling_identity(1, 1000, || pm.get_package_info(pkg, 0, 0)).ok().flatten().is_some();
            self.saw.lock().unwrap().push((b.action.clone(), found));
        }
    }
    fn kill_app(&self, _p: &str, _u: i32, _user: i32, _r: &str) {}
}

fn service_with(sink: Arc<dyn BroadcastSink>, dir: &std::path::Path) -> PmService {
    let data = dir.to_string_lossy().into_owned();
    std::fs::create_dir_all(dir.join("app")).unwrap();
    let deps = Deps::new(default_config(&data), &format!("{data}/system/rbpm"), Arc::new(FakeInstalld::default()), Arc::new(FakePermissions::default()), sink, Arc::new(RecordingPrompt::default()));
    let svc = PmService::new(deps);
    svc.boot(&boot_partitions(&format!("{data}/rootfs"), &data));
    svc
}

#[test]
fn a_broadcast_sink_may_query_the_package_manager_without_deadlocking() {
    let dir = std::env::temp_dir().join(format!("rbsvc-pm-conc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let sink = Arc::new(Reentrant { pm: Mutex::new(None), saw: Mutex::new(vec![]) });
    let svc = service_with(sink.clone(), &dir);
    *sink.pm.lock().unwrap() = Some(PmClient::new(svc.package_binder()));
    let src = dir.join("n.apk");
    std::fs::write(&src, NOTIFYTEST).unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let d2 = done.clone();
    let s2 = svc.clone();
    let p = src.to_string_lossy().into_owned();
    let t = std::thread::spawn(move || {
        let r = s2.install_path(&p, None, 0);
        d2.store(true, Ordering::SeqCst);
        r
    });
    for _ in 0..200 {
        if done.load(Ordering::SeqCst) {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(done.load(Ordering::SeqCst), "deadlock: the install did not finish");
    assert!(t.join().unwrap().ok());
    let saw = sink.saw.lock().unwrap().clone();
    assert!(saw.iter().any(|(a, found)| a == "android.intent.action.PACKAGE_ADDED" && *found), "{saw:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn queries_from_many_threads_while_packages_are_installed_and_removed() {
    let rig = Rig::new();
    let stop = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let mut threads = vec![];
    for i in 0..4 {
        let pm = rig.pm.clone();
        let (stop, calls) = (stop.clone(), calls.clone());
        threads.push(std::thread::spawn(move || {
            rbbinder::with_calling_identity(10 + i, 2000, || {
                while !stop.load(Ordering::SeqCst) {
                    let l = pm.get_installed_packages(0, 0).unwrap();
                    for p in &l {
                        // every listed package is internally consistent
                        assert!(p.package_name.is_some() && p.application_info.is_some());
                    }
                    let _ = pm.get_package_info(NOTIFYTEST_PKG, 0, 0).unwrap();
                    calls.fetch_add(1, Ordering::SeqCst);
                }
            })
        }));
    }
    for _ in 0..3 {
        rig.install(NOTIFYTEST_PKG, NOTIFYTEST);
        rig.install(IME_PKG, IME);
        rig.as_shell(|| rig.pm.delete_package(NOTIFYTEST_PKG, 0, 0)).unwrap();
        rig.as_shell(|| rig.pm.delete_package(IME_PKG, 0, 0)).unwrap();
    }
    stop.store(true, Ordering::SeqCst);
    for t in threads {
        t.join().unwrap();
    }
    assert!(calls.load(Ordering::SeqCst) > 4);
    assert!(rig.as_shell(|| rig.pm.get_package_info(NOTIFYTEST_PKG, 0, 0)).unwrap().is_none());
}
