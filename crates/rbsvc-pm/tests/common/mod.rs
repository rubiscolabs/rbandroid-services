//! Shared rig of the tests: a package manager over a temp data root with the fake seams, and a client built from the
//! generated proxies / `rbsvc_pm::client`.
#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use rbbinder::{SpIBinder, Status};

use rbsvc_pm::client::*;
use rbsvc_pm::fakes::*;
use rbsvc_pm::install::{boot_partitions, default_config};
use rbsvc_pm::{Deps, PmService};

pub const NOTIFYTEST: &[u8] = include_bytes!("../../../rbapk/tests/fixtures/notifytest.apk");
pub const IME: &[u8] = include_bytes!("../../../rbapk/tests/fixtures/rubisco-ime.apk");
pub const BARS: &[u8] = include_bytes!("../../../rbapk/tests/fixtures/rubisco-bars.apk");
pub const BASIC: &[u8] = include_bytes!("../../../rbapk/tests/fixtures/basic.apk");
pub const ORIGINAL: &[u8] = include_bytes!("../../../rbapk/tests/fixtures/original.apk");

pub const NOTIFYTEST_PKG: &str = "com.rubisco.notifytest";
pub const IME_PKG: &str = "com.rubisco.android.ime";
pub const BARS_PKG: &str = "com.rubisco.android.bars";

pub const SHELL_PID: i32 = 4000;
pub const SHELL_UID: u32 = 2000;

static N: AtomicU32 = AtomicU32::new(0);

pub struct Rig {
    pub svc: PmService,
    pub installd: Arc<FakeInstalld>,
    pub perms: Arc<FakePermissions>,
    pub bcast: Arc<RecordingBroadcasts>,
    pub prompt: Arc<RecordingPrompt>,
    pub dir: PathBuf,
    pub pm: PmClient,
}

impl Rig {
    pub fn new() -> Rig {
        let dir = std::env::temp_dir().join(format!("rbsvc-pm-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("app")).unwrap();
        let data = dir.to_string_lossy().into_owned();
        let installd = Arc::new(FakeInstalld::default());
        let perms = Arc::new(FakePermissions::default());
        let bcast = Arc::new(RecordingBroadcasts::default());
        let prompt = Arc::new(RecordingPrompt::default());
        let deps = Deps::new(default_config(&data), &format!("{data}/system/rbpm"), installd.clone(), perms.clone(), bcast.clone(), prompt.clone());
        let svc = PmService::new(deps);
        svc.boot(&boot_partitions(&format!("{data}/rootfs"), &data));
        let pm = PmClient::new(svc.package_binder());
        Rig { svc, installd, perms, bcast, prompt, dir, pm }
    }

    /// Writes `bytes` as a file in the rig directory and returns the path.
    pub fn file(&self, name: &str, bytes: &[u8]) -> String {
        let p = self.dir.join("src").join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, bytes).unwrap();
        p.to_string_lossy().into_owned()
    }

    /// Installs an APK like `pm install` (no session) and returns its uid.
    pub fn install(&self, pkg: &str, bytes: &[u8]) -> i32 {
        let path = self.file(&format!("{pkg}.apk"), bytes);
        let r = self.svc.install_path(&path, Some("com.android.shell"), 0);
        assert!(r.ok(), "install {pkg}: {r:?}");
        self.uid_of(pkg)
    }

    pub fn uid_of(&self, pkg: &str) -> i32 {
        self.svc.with_pm(|pm| pm.get_package_uid(rbpm::Caller::system(), pkg, 0, 0))
    }

    /// Runs `f` as an app process with `uid`.
    pub fn as_app<R>(&self, uid: i32, f: impl FnOnce() -> R) -> R {
        rbbinder::with_calling_identity(uid + 1, uid as u32, f)
    }

    pub fn as_shell<R>(&self, f: impl FnOnce() -> R) -> R {
        rbbinder::with_calling_identity(SHELL_PID, SHELL_UID, f)
    }

    pub fn as_system<R>(&self, f: impl FnOnce() -> R) -> R {
        rbbinder::with_calling_identity(1, 1000, f)
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub fn dummy_binder() -> SpIBinder {
    SpIBinder::new_local(rbbinder::binder::FnService { descriptor: "x.IDummy".to_string(), f: (|_c: u32, _d: &mut rbbinder::Parcel, _r: &mut rbbinder::Parcel, _f: u32| 0) as fn(u32, &mut rbbinder::Parcel, &mut rbbinder::Parcel, u32) -> i32 })
}

/// An `IPackageInstallerCallback` that records the events.
#[derive(Default, Clone)]
pub struct Events(pub Arc<Mutex<Vec<String>>>);

impl Events {
    pub fn all(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

impl rbifaces::r#gen::android::content::pm::i_package_installer_callback::IPackageInstallerCallback for Events {
    fn on_session_created(&self, id: i32) -> rbbinder::Result<()> {
        self.0.lock().unwrap().push(format!("created {id}"));
        Ok(())
    }
    fn on_session_badging_changed(&self, id: i32) -> rbbinder::Result<()> {
        self.0.lock().unwrap().push(format!("badging {id}"));
        Ok(())
    }
    fn on_session_active_changed(&self, id: i32, active: bool) -> rbbinder::Result<()> {
        self.0.lock().unwrap().push(format!("active {id} {active}"));
        Ok(())
    }
    fn on_session_progress_changed(&self, id: i32, p: f32) -> rbbinder::Result<()> {
        self.0.lock().unwrap().push(format!("progress {id} {p:.2}"));
        Ok(())
    }
    fn on_session_finished(&self, id: i32, ok: bool) -> rbbinder::Result<()> {
        self.0.lock().unwrap().push(format!("finished {id} {ok}"));
        Ok(())
    }
}

pub fn callback_binder(e: Events) -> SpIBinder {
    rbifaces::r#gen::android::content::pm::i_package_installer_callback::PackageInstallerCallbackStub::new(e).into_binder()
}

pub fn exc_code(e: &Status) -> i32 {
    e.exception_code().unwrap_or(0)
}
