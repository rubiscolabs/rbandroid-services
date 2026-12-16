//! The package manager over a REAL binder device with a REAL `rbinstalld` service and real processes, run by the VM rig
//! (`cargo test -p rbsvc-pm --test vm`: runner `tools/vm/run.sh`, root, host kernel, binderfs).
//!
//! No libtest harness: the binary re-execs itself as (a) an unprivileged app process (setuid) and (b) the `rbpm-install`
//! CLI (selected by `argv[0]`), and one test sets the process environment for the real `dex2oat`.
//!
//! | test | what |
//! |---|---|
//! | `session_install_query_uninstall_over_real_binder` | sessions, fd passing, `IntentSender` callbacks, installer callbacks, app data created by the real installd on a real file system, uninstall |
//! | `an_unprivileged_app_process_installs_with_user_confirmation` | a child process with uid 10000: visibility filtering by the kernel-reported uid, pending user action, shell answer |
//! | `the_rbpm_install_cli_installs_lists_and_uninstalls` | the CLI binary logic against the service |
//! | `a_real_apk_dexopted_by_the_real_dex2oat` | needs the Android disk image (`crates/rbsvc-pm/tests/real-dex2oat.sh`); skipped with a message otherwise |

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rbbinder::{ProcessState, SpIBinder, binderfs};
use rbinstalld::client::InstalldClient;
use rbinstalld::exec::RealSpawner;
use rbinstalld::fs::RealFs;
use rbinstalld::layout::Layout;
use rbinstalld::props::MapProps;
use rbinstalld::{Installd, InstalldService};
use rbpm::host::{CreateAppDataRequest, DexoptRequest, ExtractLibsRequest, HostResult};
use rbsm::ServiceManager;
use rbsvc_pm::client::*;
use rbsvc_pm::fakes::*;
use rbsvc_pm::install::{boot_partitions, default_config};
use rbsvc_pm::installd::BinderInstalld;
use rbsvc_pm::traits::InstalldApi;
use rbsvc_pm::{Deps, PmService};

const NOTIFYTEST: &[u8] = include_bytes!("../../rbapk/tests/fixtures/notifytest.apk");
const IME: &[u8] = include_bytes!("../../rbapk/tests/fixtures/rubisco-ime.apk");
const NOTIFYTEST_PKG: &str = "com.rubisco.notifytest";
const IME_PKG: &str = "com.rubisco.android.ime";

/// The real installd for everything but dexopt (there is no dex2oat in the plain VM).
struct SkipDexopt(BinderInstalld);

impl InstalldApi for SkipDexopt {
    fn create_app_data(&self, r: &CreateAppDataRequest) -> HostResult {
        self.0.create_app_data(r)
    }
    fn destroy_app_data(&self, p: &str, u: i32, f: i32) -> HostResult {
        self.0.destroy_app_data(p, u, f)
    }
    fn clear_app_data(&self, p: &str, u: i32, c: bool) -> HostResult {
        self.0.clear_app_data(p, u, c)
    }
    fn dexopt(&self, _r: &DexoptRequest) -> HostResult {
        Ok(())
    }
    fn extract_native_libs(&self, r: &ExtractLibsRequest) -> HostResult {
        self.0.extract_native_libs(r)
    }
}

struct World {
    root: String,
    dev: std::path::PathBuf,
    svc: PmService,
    prompt: Arc<RecordingPrompt>,
    bcast: Arc<RecordingBroadcasts>,
    installd: Arc<Installd>,
    pm: PmClient,
    cm: SpIBinder,
    _ps: Vec<Arc<ProcessState>>,
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn world(name: &str, skip_dexopt: bool, props: &[(&str, &str)]) -> World {
    let mount = binderfs::sandbox_mount().expect("RB_BINDERFS (run through tools/vm/run.sh)");
    let dev = binderfs::create_device(&mount, &format!("{name}-{}", std::process::id())).unwrap();
    let sm_ps = ProcessState::open(&dev, 4).unwrap();
    sm_ps.become_context_manager(Arc::new(ServiceManager::new())).unwrap();
    sm_ps.start_thread_pool();

    let root = std::env::temp_dir().join(format!("rbsvc-pm-vm-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
    let root = root.to_str().unwrap().to_string();
    let installd = Arc::new(Installd::new(Layout::new(&root), Arc::new(RealFs), Arc::new(MapProps::from_pairs(props)), Arc::new(RealSpawner), Arc::new(RealSpawner)));
    installd.init_layout(0).unwrap();
    installd.initialize_directories().unwrap();
    let ips = ProcessState::open(&dev, 8).unwrap();
    rbinstalld::service::register(&ips.context_manager(), &SpIBinder::new_local(InstalldService::new(installd.clone()))).unwrap();
    ips.start_thread_pool();

    // the package manager process: its own binder connection, an installd client over it
    let pps = ProcessState::open(&dev, 8).unwrap();
    let client = InstalldClient::connect(&pps.context_manager()).unwrap().expect("installd registered");
    let real: Arc<dyn InstalldApi> = if skip_dexopt { Arc::new(SkipDexopt(BinderInstalld::new(client))) } else { Arc::new(BinderInstalld::new(client)) };
    let perms = Arc::new(FakePermissions::default());
    let bcast = Arc::new(RecordingBroadcasts::default());
    let prompt = Arc::new(RecordingPrompt::default());
    let store = format!("{root}/system/rbpm");
    let deps = Deps::new(default_config(&root), &store, real, perms, bcast.clone(), prompt.clone());
    let handles = rbsvc_pm::install(&pps.context_manager(), deps).unwrap();
    pps.start_thread_pool();
    handles.service.boot(&boot_partitions(&format!("{root}/rootfs"), &root));

    let cps = ProcessState::open(&dev, 4).unwrap();
    cps.start_thread_pool();
    let cm = cps.context_manager();
    let pm = PmClient::connect(&cm).unwrap().expect("package registered");
    World { root, dev, svc: handles.service, prompt, bcast, installd, pm, cm, _ps: vec![sm_ps, ips, pps, cps] }
}

fn write_tmp(name: &str, bytes: &[u8]) -> String {
    let p = std::env::temp_dir().join(format!("rbsvc-pm-vm-src-{}-{name}", std::process::id()));
    fs::write(&p, bytes).unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o644)).unwrap();
    p.to_str().unwrap().to_string()
}

/// Installs `bytes` through a session as the (root) test process and returns the final status extras.
fn session_install(w: &World, installer_pkg: &str, bytes: &[u8]) -> (i32, Option<String>, i32, Option<String>, i32) {
    let installer = w.pm.installer().unwrap();
    let id = installer.create_session(&rbabi_pm::SessionParams::new(1), installer_pkg, 0).unwrap();
    let s = installer.open_session(id).unwrap();
    s.write_file("base.apk", bytes).unwrap();
    let status = StatusReceiver::new();
    s.commit(&status.sender()).unwrap();
    s.close().unwrap();
    let got = status.wait_for(1, Duration::from_secs(120));
    assert!(!got.is_empty(), "no status within 120 s");
    status_of(&got[0])
}

fn find_dirs(root: &std::path::Path, name: &str, skip: &str, out: &mut Vec<std::path::PathBuf>) {
    if let Ok(rd) = fs::read_dir(root) {
        for e in rd.flatten() {
            let p = e.path();
            if p.to_string_lossy().contains(skip) {
                continue;
            }
            if p.is_dir() {
                if e.file_name() == name {
                    out.push(p.clone());
                }
                find_dirs(&p, name, skip, out);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------

fn session_install_query_uninstall_over_real_binder() {
    let w = world("sess", true, &[]);
    let ime = w.svc.install_path(&write_tmp("ime.apk", IME), None, 0);
    assert!(ime.ok(), "{ime:?}");
    let events = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    struct Cb(Arc<std::sync::Mutex<Vec<String>>>);
    impl rbifaces::r#gen::android::content::pm::i_package_installer_callback::IPackageInstallerCallback for Cb {
        fn on_session_created(&self, id: i32) -> rbbinder::Result<()> {
            self.0.lock().unwrap().push(format!("created {id}"));
            Ok(())
        }
        fn on_session_finished(&self, id: i32, ok: bool) -> rbbinder::Result<()> {
            self.0.lock().unwrap().push(format!("finished {id} {ok}"));
            Ok(())
        }
    }
    let cb = rbifaces::r#gen::android::content::pm::i_package_installer_callback::PackageInstallerCallbackStub::new(Cb(events.clone())).into_binder();
    w.pm.installer().unwrap().register_callback(&cb, 0).unwrap();

    let (st, msg, legacy, pkg, sid) = session_install(&w, IME_PKG, NOTIFYTEST);
    assert_eq!((st, legacy), (0, 1), "{msg:?}"); // INSTALL_SUCCEEDED is 1
    assert_eq!(pkg.as_deref(), Some(NOTIFYTEST_PKG));
    // queries over the kernel (root is the caller: sees everything)
    let pi = w.pm.get_package_info(NOTIFYTEST_PKG, rbpm::consts::GET_ACTIVITIES as i64, 0).unwrap().unwrap();
    let app = pi.application_info.unwrap();
    assert!(app.uid >= 10000);
    assert!(pi.activities.unwrap().iter().any(|a| a.component.item.name.as_deref() == Some("com.rubisco.notifytest.Pip")));
    let src = w.pm.get_install_source_info(NOTIFYTEST_PKG, 0).unwrap().unwrap();
    assert_eq!(src.installing_package_name.as_deref(), Some(IME_PKG));
    // the real installd made the app's data directories on the real file system, owned by the app
    let mut dirs = vec![];
    find_dirs(std::path::Path::new(&w.root), NOTIFYTEST_PKG, "/app/", &mut dirs);
    assert!(!dirs.is_empty(), "no data directory for the package under {}", w.root);
    let ce = dirs.iter().find(|d| d.to_string_lossy().ends_with(&format!("/user/0/{NOTIFYTEST_PKG}"))).expect("the CE data directory");
    let owner = fs::metadata(ce).unwrap().uid();
    assert_eq!(owner as i32, app.uid, "{dirs:?}");
    // the installed code is where the core put it
    assert!(std::path::Path::new(app.source_dir.as_deref().unwrap()).exists());
    // installer callbacks arrived over the kernel (oneway, from the package manager's process)
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !events.lock().unwrap().iter().any(|e| e.starts_with("finished")) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let ev = events.lock().unwrap().clone();
    assert!(ev.contains(&format!("created {sid}")) && ev.contains(&format!("finished {sid} true")), "{ev:?}");
    // broadcasts
    assert!(w.bcast.actions().iter().any(|a| a == "android.intent.action.PACKAGE_ADDED"));
    // uninstall through the installer
    let status = StatusReceiver::new();
    w.pm.installer().unwrap().uninstall(NOTIFYTEST_PKG, IME_PKG, 0, &status.sender(), 0).unwrap();
    let got = status.wait_for(1, Duration::from_secs(30));
    assert_eq!(status_of(&got[0]).0, 0);
    assert!(w.pm.get_package_info(NOTIFYTEST_PKG, 0, 0).unwrap().is_none());
    let mut dirs = vec![];
    find_dirs(std::path::Path::new(&w.root), NOTIFYTEST_PKG, "/app/", &mut dirs);
    assert!(dirs.is_empty(), "app data left behind: {dirs:?}");
    // a wrong interface token over the kernel is a SecurityException, an unknown code UNKNOWN_TRANSACTION
    let mut d = rbbinder::Parcel::new();
    d.write_interface_token("android.content.pm.IWrong");
    let mut r = w.pm.binder.transact(3, &d, 0).unwrap();
    assert_eq!(rbbinder::Status::read_header(&mut r).unwrap_err().exception_code(), Some(rbbinder::status::EX_SECURITY));
    let mut d = rbbinder::Parcel::new();
    d.write_interface_token("android.content.pm.IPackageManager");
    assert_eq!(w.pm.binder.transact(9999, &d, 0).err(), Some(rbbinder::status::UNKNOWN_TRANSACTION));
}

fn an_unprivileged_app_process_installs_with_user_confirmation() {
    let w = world("app", true, &[]);
    let ime = w.svc.install_path(&write_tmp("ime2.apk", IME), None, 0);
    assert!(ime.ok(), "{ime:?}");
    let uid = w.svc.with_pm(|pm| pm.get_package_uid(rbpm::Caller::system(), IME_PKG, 0, 0));
    assert!(uid >= 10000);
    let apk = write_tmp("notify.apk", NOTIFYTEST);
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .env("RB_PM_CHILD_DEVICE", &w.dev)
        .env("RB_PM_CHILD_UID", uid.to_string())
        .env("RB_PM_CHILD_APK", &apk)
        .spawn()
        .unwrap();
    // the child's commit needs the user: wait for the shell prompt, accept it
    let deadline = Instant::now() + Duration::from_secs(60);
    let req = loop {
        if let Some(r) = w.prompt.requests.lock().unwrap().first().cloned() {
            break r;
        }
        assert!(Instant::now() < deadline, "no confirmation request within 60 s");
        if let Some(st) = child.try_wait().unwrap() {
            panic!("the app process ended early: {st:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    w.svc.set_permissions_result(req.session_id, true).unwrap();
    let st = child.wait().unwrap();
    assert_eq!(st.code(), Some(0), "the app process reported a failure ({st:?})");
    assert!(w.pm.get_package_info(NOTIFYTEST_PKG, 0, 0).unwrap().is_some());
}

/// The re-exec'd app: opens the binder as root, becomes `uid`, installs through a session (pending user action, then the
/// shell accepts), and checks the visibility rules apply to its kernel-reported uid.
fn app_child(dev: &str, uid: u32, apk: &str) -> i32 {
    let ps = ProcessState::open(dev, 4).unwrap();
    ps.start_thread_pool();
    let pm = PmClient::connect(&ps.context_manager()).unwrap().unwrap();
    let bytes = fs::read(apk).unwrap();
    // SAFETY: changing the identity of this (single purpose) process.
    unsafe {
        assert_eq!(libc::setgid(uid), 0);
        assert_eq!(libc::setuid(uid), 0);
    }
    if pm.get_packages_for_uid(uid as i32).unwrap() != Some(vec![IME_PKG.to_string()]) {
        return 10;
    }
    if pm.get_name_for_uid(uid as i32).unwrap().as_deref() != Some(IME_PKG) {
        return 11;
    }
    if pm.get_package_info(IME_PKG, 0, 0).unwrap().is_none() {
        return 12; // an app sees itself
    }
    // another user's data needs INTERACT_ACROSS_USERS_FULL
    if pm.get_package_info(IME_PKG, 0, 10).err().and_then(|e| e.exception_code()) != Some(rbbinder::status::EX_SECURITY) {
        return 13;
    }
    let installer = pm.installer().unwrap();
    let id = match installer.create_session(&rbabi_pm::SessionParams::new(1), IME_PKG, 0) {
        Ok(i) => i,
        Err(_) => return 20,
    };
    let s = installer.open_session(id).unwrap();
    s.write_file("base.apk", &bytes).unwrap();
    let status = StatusReceiver::new();
    s.commit(&status.sender()).unwrap();
    let got = status.wait_for(2, Duration::from_secs(60));
    if got.len() < 2 {
        return 21;
    }
    if status_of(&got[0]).0 != -1 {
        return 22; // the first status is "pending user action"
    }
    if status_of(&got[1]).0 != 0 {
        return 23;
    }
    // the freshly installed app is invisible to an app that did not declare <queries>
    match pm.get_package_info(NOTIFYTEST_PKG, 0, 0) {
        Ok(None) => 0,
        _ => 24,
    }
}

fn the_rbpm_install_cli_installs_lists_and_uninstalls() {
    let w = world("cli", true, &[]);
    let dev = w.dev.to_str().unwrap().to_string();
    let apk = write_tmp("cli-notify.apk", NOTIFYTEST);
    let run = |args: &[&str]| -> (i32, String) {
        use std::os::unix::process::CommandExt;
        let out = std::process::Command::new(std::env::current_exe().unwrap()).arg0("rbpm-install").arg("--device").arg(&dev).args(args).output().unwrap();
        (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr))
    };
    let (code, out) = run(&["install", &apk]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("status=0") && out.contains(&format!("package={NOTIFYTEST_PKG}")), "{out}");
    let (code, out) = run(&["list"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains(&format!("package:{NOTIFYTEST_PKG} versionCode:1")), "{out}");
    let (code, out) = run(&["info", NOTIFYTEST_PKG]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("activity:com.rubisco.notifytest.Pip") && out.contains("permission:android.permission.POST_NOTIFICATIONS"), "{out}");
    // installing the same version again replaces it (the CLI sets INSTALL_REPLACE_EXISTING)
    let (code, out) = run(&["install", &apk]);
    assert_eq!(code, 0, "{out}");
    assert!(w.bcast.actions().iter().any(|a| a == "android.intent.action.PACKAGE_REPLACED"), "{:?}", w.bcast.actions());
    let (code, out) = run(&["uninstall", NOTIFYTEST_PKG]);
    assert_eq!(code, 0, "{out}");
    let (code, _) = run(&["info", NOTIFYTEST_PKG]);
    assert_eq!(code, 1);
    let (code, _) = run(&["bogus"]);
    assert_eq!(code, 2);
    let _ = &w.cm;
    let _ = &w.installd;
}

fn bind_mount(src: &str, dst: &str) {
    if fs::metadata(src).unwrap().is_dir() {
        fs::create_dir_all(dst).unwrap_or_else(|e| panic!("mkdir {dst}: {e}"));
    } else if !std::path::Path::new(dst).exists() {
        fs::write(dst, b"").unwrap_or_else(|e| panic!("touch {dst}: {e}"));
    }
    let (s, d) = (std::ffi::CString::new(src).unwrap(), std::ffi::CString::new(dst).unwrap());
    // SAFETY: valid C strings.
    let r = unsafe { libc::mount(s.as_ptr(), d.as_ptr(), std::ptr::null(), libc::MS_BIND | libc::MS_REC, std::ptr::null()) };
    assert_eq!(r, 0, "bind {src} -> {dst}: {}", std::io::Error::last_os_error());
}

/// A real fixture APK installed by the package manager, dexopted by the real `dex2oat64` of the Android 16 image through
/// the real installd service. Needs the rig started by `crates/rbsvc-pm/tests/real-dex2oat.sh`.
fn a_real_apk_dexopted_by_the_real_dex2oat() {
    if std::env::var("RB_REAL_DEX2OAT").as_deref() != Ok("1") {
        println!("    skipped: needs the Android disk image (run crates/rbsvc-pm/tests/real-dex2oat.sh after tools/android/extract.sh + smoke.sh)");
        return;
    }
    assert!(fs::symlink_metadata("/mnt/data/system/bin/linker64").is_ok(), "the android-root.ext4 disk is not at /mnt/data");
    for d in ["system", "apex", "system_ext", "product", "vendor"] {
        bind_mount(&format!("/mnt/data/{d}"), &format!("/{d}"));
    }
    bind_mount("/rbs/properties", "/dev/__properties__");
    fs::create_dir_all("/dev/socket").unwrap();
    let logd = std::os::unix::net::UnixDatagram::bind("/dev/socket/logdw").unwrap();
    fs::set_permissions("/dev/socket/logdw", fs::Permissions::from_mode(0o666)).unwrap();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = logd.recv(&mut buf) {
            if n > 12 && std::env::var_os("RB_INSTALLD_TRACE").is_some() {
                let text: Vec<u8> = buf[12..n].iter().map(|b| if *b == 0 { b' ' } else { *b }).collect();
                eprintln!("[logd] {}", String::from_utf8_lossy(&text[1..]).trim_end());
            }
        }
    });
    fs::create_dir_all("/linkerconfig").unwrap();
    let lc = std::process::Command::new("/apex/com.android.runtime/bin/linkerconfig").args(["--target", "/linkerconfig"]).output().unwrap();
    assert!(lc.status.success(), "linkerconfig: {}", String::from_utf8_lossy(&lc.stderr));

    let w = world(
        "realdex",
        false,
        &[
            ("ro.product.cpu.abilist64", "x86_64"),
            ("dalvik.vm.dex2oat64.enabled", "true"),
            ("dalvik.vm.isa.x86_64.variant", "x86_64"),
            ("dalvik.vm.isa.x86_64.features", "default"),
        ],
    );
    // SAFETY: no other thread reads the environment concurrently in this test process (the binder threads do not).
    unsafe {
        std::env::set_var("ANDROID_ROOT", "/system");
        std::env::set_var("ANDROID_DATA", &w.root);
        std::env::set_var("ANDROID_ART_ROOT", "/apex/com.android.art");
        std::env::set_var("ANDROID_I18N_ROOT", "/apex/com.android.i18n");
        std::env::set_var("ANDROID_TZDATA_ROOT", "/apex/com.android.tzdata");
        std::env::set_var("ANDROID_STORAGE", "/storage");
    }
    let cp_env = fs::read_to_string("/rbs/classpaths.env").unwrap();
    let jars = cp_env.lines().find_map(|l| l.strip_prefix("export DEX2OATBOOTCLASSPATH ")).expect("DEX2OATBOOTCLASSPATH").trim().to_string();
    for l in cp_env.lines().filter_map(|l| l.strip_prefix("export ")) {
        if let Some((k, v)) = l.split_once(' ') {
            // SAFETY: as above.
            unsafe { std::env::set_var(k, v.trim()) };
        }
    }
    let img_dir = format!("{}/dalvik-cache/x86_64", w.root);
    fs::create_dir_all(&img_dir).unwrap();
    let mut cmd = std::process::Command::new("/apex/com.android.art/bin/dex2oat64");
    cmd.args(["--runtime-arg", "-Xms64m", "--runtime-arg", "-Xmx512m"]);
    for j in jars.split(':') {
        cmd.arg(format!("--dex-file={j}")).arg(format!("--dex-location={j}"));
    }
    cmd.args([
        &format!("--oat-file={img_dir}/boot.oat"),
        &format!("--oat-location={img_dir}/boot.oat"),
        &format!("--image={img_dir}/boot.art"),
        "--image-format=lz4",
        "--base=0x70000000",
        "--instruction-set=x86_64",
        "--instruction-set-variant=x86_64",
        "--instruction-set-features=default",
        "--compiler-filter=verify",
        "--runtime-arg",
        &format!("-Xbootclasspath:{jars}"),
        "--runtime-arg",
        &format!("-Xbootclasspath-locations:{jars}"),
        "-j4",
    ]);
    let t0 = Instant::now();
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "boot image: {:?}\n{}", out.status, String::from_utf8_lossy(&out.stderr));
    println!("    boot image built in {:?}", t0.elapsed());
    w.installd.set_property("dalvik.vm.boot-image", &format!("{}/dalvik-cache/boot.art", w.root));

    // the install: a session of a real fixture APK, by the (root) shell, dexopted by the real tool
    let t0 = Instant::now();
    let (st, msg, legacy, pkg, _) = session_install(&w, "com.android.shell", NOTIFYTEST);
    println!("    install (copy, verify, dexopt, commit) took {:?}", t0.elapsed());
    assert_eq!((st, legacy), (0, 1), "{msg:?}");
    assert_eq!(pkg.as_deref(), Some(NOTIFYTEST_PKG));
    let app = w.pm.get_application_info(NOTIFYTEST_PKG, 0, 0).unwrap().unwrap();
    let code_dir = std::path::Path::new(app.source_dir.as_deref().unwrap()).parent().unwrap().to_path_buf();
    let odex = code_dir.join("oat/x86_64/base.odex");
    let vdex = code_dir.join("oat/x86_64/base.vdex");
    let o = fs::read(&odex).unwrap_or_else(|e| panic!("{}: {e} (dir: {:?})", odex.display(), fs::read_dir(&code_dir).map(|r| r.flatten().map(|e| e.path()).collect::<Vec<_>>())));
    assert_eq!(&o[..4], b"\x7fELF", "an oat file is an ELF");
    assert!(o.windows(4).any(|w| w == b"oat\n"));
    assert_eq!(&fs::read(&vdex).unwrap()[..4], b"vdex");
    let dump = std::process::Command::new("/apex/com.android.art/bin/oatdump").args([&format!("--oat-file={}", odex.display()), "--header-only"]).env("LD_LIBRARY_PATH", "").output().unwrap();
    let text = String::from_utf8_lossy(&dump.stdout).to_string() + &String::from_utf8_lossy(&dump.stderr);
    assert!(dump.status.success(), "oatdump: {text}");
    println!("    oatdump agrees: {}", text.lines().find(|l| l.contains("compiler-filter") || l.contains("Compiler")).unwrap_or("(header ok)"));
}

fn main() {
    let argv0 = std::env::args().next().unwrap_or_default();
    if argv0.rsplit('/').next() == Some("rbpm-install") {
        std::process::exit(rbsvc_pm::cli::run(std::env::args().skip(1).collect()));
    }
    if let Ok(dev) = std::env::var("RB_PM_CHILD_DEVICE") {
        let uid: u32 = std::env::var("RB_PM_CHILD_UID").unwrap().parse().unwrap();
        let apk = std::env::var("RB_PM_CHILD_APK").unwrap();
        std::process::exit(app_child(&dev, uid, &apk));
    }
    if binderfs::sandbox_mount().is_none() {
        println!("vm tests skipped: no binderfs (run through tools/vm/run.sh: `cargo test -p rbsvc-pm --test vm`)");
        return;
    }
    let filters: Vec<String> = std::env::args().skip(1).filter(|a| !a.starts_with('-')).collect();
    let tests: &[(&str, fn())] = &[
        ("session_install_query_uninstall_over_real_binder", session_install_query_uninstall_over_real_binder),
        ("an_unprivileged_app_process_installs_with_user_confirmation", an_unprivileged_app_process_installs_with_user_confirmation),
        ("the_rbpm_install_cli_installs_lists_and_uninstalls", the_rbpm_install_cli_installs_lists_and_uninstalls),
        ("a_real_apk_dexopted_by_the_real_dex2oat", a_real_apk_dexopted_by_the_real_dex2oat),
    ];
    let mut failed = vec![];
    for (name, f) in tests {
        if !filters.is_empty() && !filters.iter().any(|x| name.contains(x.as_str())) {
            continue;
        }
        println!("test {name} ...");
        let t0 = Instant::now();
        match std::panic::catch_unwind(f) {
            Ok(()) => println!("test {name} ... ok ({:?})", t0.elapsed()),
            Err(_) => {
                println!("test {name} ... FAILED");
                failed.push(*name);
            }
        }
    }
    println!("\nvm tests: {} failed{}", failed.len(), if failed.is_empty() { String::new() } else { format!(": {failed:?}") });
    std::process::exit(if failed.is_empty() { 0 } else { 1 });
}
