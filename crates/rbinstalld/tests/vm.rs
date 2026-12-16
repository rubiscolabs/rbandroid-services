//! installd over a real binder device, with real fork/exec, as root: run by the VM rig
//! (`cargo test -p rbinstalld --test vm`, runner tools/vm/run.sh).
//!
//! No libtest harness: this binary is also the *fake dex2oat / profman / dexoptanalyzer* the
//! daemon execs (copied to `/apex/com.android.art/bin/<name>` inside the throw-away VM, selected
//! by `argv[0]`), so the descriptor passing, privilege dropping, flock, timeouts and kill paths are
//! exercised for real. A few filter words on the command line select tests by substring.

use std::fs;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rbbinder::status::*;
use rbbinder::{binderfs, Parcel, ProcessState, SpIBinder, Status};
use rbinstalld::exec::*;
use rbinstalld::fs::{Fs, RealFs};
use rbinstalld::layout::Layout;
use rbinstalld::props::MapProps;
use rbinstalld::service::{code, register, write_create_app_data_args, read_create_app_data_result, DESCRIPTOR};
use rbinstalld::types::*;
use rbinstalld::{Installd, InstalldService};
use rbsm::ServiceManager;

const PKG: &str = "com.example.app";
const UID: u32 = 10123;
const MODE_FILE: &str = "/tmp/rb-fake-mode";
const ART_BIN: &str = "/apex/com.android.art/bin";

// =============================================================================================
// the fake tools (this binary, exec'd under another name)
// =============================================================================================

fn open_fds() -> Vec<i32> {
    let mut v = vec![];
    if let Ok(rd) = fs::read_dir("/proc/self/fd") {
        for e in rd.flatten() {
            let n: i32 = e.file_name().to_string_lossy().parse().unwrap_or(-1);
            let target = fs::read_link(e.path()).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
            if !target.ends_with("/fd") && n >= 0 {
                v.push(n);
            }
        }
    }
    v.sort();
    v
}

fn fd_arg(args: &[String], flag: &str) -> Option<i32> {
    args.iter().find_map(|a| a.strip_prefix(flag)).and_then(|v| v.parse().ok())
}

fn write_to_fd(fd: i32, data: &[u8]) {
    // SAFETY: a descriptor handed to us on the command line.
    let mut f = std::mem::ManuallyDrop::new(unsafe { fs::File::from_raw_fd(fd) });
    use std::io::Write;
    f.write_all(data).unwrap();
}

fn fake_mode() -> String {
    fs::read_to_string(MODE_FILE).unwrap_or_default().trim().to_string()
}

fn apply_mode(mode: &str) -> Option<i32> {
    match mode {
        "sleep" => {
            std::thread::sleep(Duration::from_secs(60));
            Some(0)
        }
        m if m.starts_with("exit:") => Some(m[5..].parse().unwrap()),
        "crash" => {
            // SAFETY: raising a signal on ourselves (not SIGSEGV: Rust's handler would swallow it).
            unsafe { libc::raise(libc::SIGABRT) };
            Some(0)
        }
        _ => None,
    }
}

fn fake_dex2oat() -> i32 {
    let args: Vec<String> = std::env::args().collect();
    // what is open now: only 0-2 and what the command line names may be
    let fds = open_fds();
    if let Some(c) = apply_mode(&fake_mode()) {
        return c;
    }
    // SAFETY: plain getters.
    let (uid, gid, euid) = unsafe { (libc::getuid(), libc::getgid(), libc::geteuid()) };
    let caps = fs::read_to_string("/proc/self/status")
        .unwrap_or_default()
        .lines()
        .find(|l| l.starts_with("CapEff"))
        .unwrap_or("")
        .to_string();
    let report = format!("ODEX uid={uid} euid={euid} gid={gid} {} fds={fds:?} args={}", caps.replace('\t', " "), args[1..].join(" "));
    write_to_fd(fd_arg(&args, "--oat-fd=").unwrap(), report.as_bytes());
    write_to_fd(fd_arg(&args, "--output-vdex-fd=").unwrap(), b"VDEX");
    if let Some(fd) = fd_arg(&args, "--app-image-fd=") {
        write_to_fd(fd, b"ART");
    }
    0
}

fn fake_profman() -> i32 {
    let args: Vec<String> = std::env::args().collect();
    if let Some(fd) = fd_arg(&args, "--dump-output-to-fd=") {
        write_to_fd(fd, format!("DUMP uid={}", unsafe { libc::getuid() }).as_bytes());
    }
    apply_mode(&fake_mode()).unwrap_or(0)
}

fn fake_analyzer() -> i32 {
    apply_mode(&fake_mode()).unwrap_or(1)
}

/// `rb-fake-tool <cmd> ...`: small building blocks for the RealSpawner tests.
fn fake_tool() -> i32 {
    let a: Vec<String> = std::env::args().collect();
    match a.get(1).map(String::as_str) {
        Some("exit") => a[2].parse().unwrap(),
        Some("sleep") => {
            std::thread::sleep(Duration::from_secs(a[2].parse().unwrap()));
            0
        }
        Some("echo") => {
            println!("{}", a[2..].join(" "));
            0
        }
        Some("write-fd") => {
            write_to_fd(a[2].parse().unwrap(), b"hello from the child");
            0
        }
        Some("busy") => loop {
            std::hint::black_box(0u64);
        },
        Some("fds") => {
            println!("{:?}", open_fds());
            0
        }
        _ => 99,
    }
}

fn install_tool(path: &str) {
    if std::path::Path::new(path).exists() {
        return;
    }
    fs::create_dir_all(path.rsplit_once('/').unwrap().0).unwrap();
    fs::copy(std::env::current_exe().unwrap(), path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn set_mode(m: &str) {
    fs::write(MODE_FILE, m).unwrap();
    fs::set_permissions(MODE_FILE, fs::Permissions::from_mode(0o644)).unwrap();
}

// =============================================================================================
// environment
// =============================================================================================

struct Env {
    root: String,
    installd: Arc<Installd>,
    client: SpIBinder,
    dev: std::path::PathBuf,
    _ps: Vec<Arc<ProcessState>>,
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn env(name: &str, props: &[(&str, &str)]) -> Env {
    let mount = binderfs::sandbox_mount().expect("RB_BINDERFS (run through tools/vm/run.sh)");
    let dev = binderfs::create_device(&mount, &format!("{name}-{}", std::process::id())).unwrap();
    let sm_ps = ProcessState::open(&dev, 4).unwrap();
    sm_ps.become_context_manager(Arc::new(ServiceManager::new())).unwrap();
    sm_ps.start_thread_pool();

    let root = std::env::temp_dir().join(format!("rbinstalld-vm-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
    let root = root.to_str().unwrap().to_string();
    let p = MapProps::from_pairs(props);
    let installd = Arc::new(Installd::new(Layout::new(&root), Arc::new(RealFs), Arc::new(p), Arc::new(RealSpawner), Arc::new(RealSpawner)));
    installd.init_layout(0).unwrap();
    installd.initialize_directories().unwrap();

    let svc_ps = ProcessState::open(&dev, 8).unwrap();
    let service = SpIBinder::new_local(InstalldService::new(installd.clone()));
    register(&svc_ps.context_manager(), &service).unwrap();
    svc_ps.start_thread_pool();

    let client_ps = ProcessState::open(&dev, 2).unwrap();
    let client = get_service(&client_ps.context_manager(), "installd").expect("installd registered");
    Env { root, installd, client, dev, _ps: vec![sm_ps, svc_ps, client_ps] }
}

fn get_service(cm: &SpIBinder, name: &str) -> Option<SpIBinder> {
    let mut d = Parcel::new();
    d.write_interface_token("android.os.IServiceManager");
    d.write_str16(name);
    let mut r = cm.transact(1, &d, 0).unwrap();
    Status::read_header(&mut r).unwrap();
    r.read_strong_binder().unwrap()
}

fn call(b: &SpIBinder, c: u32, build: impl FnOnce(&mut Parcel)) -> rbbinder::Result<Parcel> {
    let mut d = Parcel::new();
    d.write_interface_token(DESCRIPTOR);
    build(&mut d);
    let mut r = b.transact(c, &d, 0).map_err(Status::Transport)?;
    Status::read_header(&mut r)?;
    Ok(r)
}

fn meta(path: &str) -> (u32, u32, u32) {
    let m = fs::metadata(path).unwrap_or_else(|e| panic!("{path}: {e}"));
    (m.mode() & 0o7777, m.uid(), m.gid())
}

fn create_args(flags: i32) -> CreateAppDataArgs {
    CreateAppDataArgs {
        uuid: None,
        package_name: PKG.into(),
        user_id: 0,
        flags,
        app_id: UID as i32,
        previous_app_id: 0,
        se_info: "default:targetSdkVersion=34".into(),
        target_sdk_version: 34,
    }
}

fn s(p: &mut Parcel, v: &str) {
    p.write_str16(v)
}
fn ns(p: &mut Parcel, v: Option<&str>) {
    p.write_string16(v)
}

// =============================================================================================
// tests
// =============================================================================================

fn t_service_is_registered_and_pingable() {
    let e = env("reg", &[]);
    assert!(e.client.ping());
    assert_eq!(e.client.interface_descriptor().unwrap(), "android.os.IInstalld");
    // an unknown code is a transport error, the wrong interface too
    let mut d = Parcel::new();
    d.write_interface_token(DESCRIPTOR);
    assert_eq!(e.client.transact(60, &d, 0).unwrap_err(), UNKNOWN_TRANSACTION);
    let mut d = Parcel::new();
    d.write_interface_token("android.os.IOther");
    assert_eq!(e.client.transact(code::SET_FIRST_BOOT, &d, 0).unwrap_err(), BAD_TYPE);
}

fn t_create_clear_destroy_app_data_on_the_real_filesystem() {
    let e = env("appdata", &[]);
    let a = create_args(FLAG_STORAGE_CE | FLAG_STORAGE_DE);
    let mut r = call(&e.client, code::CREATE_APP_DATA, |p| write_create_app_data_args(p, &a)).unwrap();
    let res = read_create_app_data_result(&mut r).unwrap();
    assert_eq!(res.exception_code, 0, "{res:?}");
    let ce = format!("{}/user/0/{PKG}", e.root);
    let de = format!("{}/user_de/0/{PKG}", e.root);
    assert_eq!(meta(&ce), (0o700, UID, UID));
    assert_eq!(meta(&format!("{ce}/cache")), (0o2771, UID, 20123));
    assert_eq!(meta(&format!("{ce}/code_cache")), (0o2771, UID, 20123));
    assert_eq!(meta(&de), (0o700, UID, UID));
    assert_eq!(meta(&format!("{}/misc/profiles/cur/0/{PKG}", e.root)), (0o700, UID, UID));
    assert_eq!(meta(&format!("{}/misc/profiles/ref/{PKG}", e.root)), (0o770, 1000, 50123));
    assert_eq!(res.ce_data_inode, fs::metadata(&ce).unwrap().ino() as i64);
    assert_eq!(res.de_data_inode, fs::metadata(&de).unwrap().ino() as i64);
    // the real extended attribute holding the cache inode
    let want = fs::metadata(format!("{ce}/cache")).unwrap().ino().to_ne_bytes().to_vec();
    assert_eq!(RealFs.getxattr(&ce, "user.inode_cache").unwrap(), Some(want));

    // the app writes data; clearAppData(cache only) then everything
    fs::write(format!("{ce}/cache/c"), b"cache").unwrap();
    fs::write(format!("{ce}/f"), b"data").unwrap();
    call(&e.client, code::CLEAR_APP_DATA, |p| {
        ns(p, None);
        s(p, PKG);
        p.write_i32(0);
        p.write_i32(FLAG_STORAGE_CE | FLAG_CLEAR_CACHE_ONLY);
        p.write_i64(res.ce_data_inode);
    })
    .unwrap();
    assert!(!std::path::Path::new(&format!("{ce}/cache/c")).exists());
    assert!(std::path::Path::new(&format!("{ce}/f")).exists());
    call(&e.client, code::CLEAR_APP_DATA, |p| {
        ns(p, None);
        s(p, PKG);
        p.write_i32(0);
        p.write_i32(FLAG_STORAGE_CE);
        p.write_i64(res.ce_data_inode);
    })
    .unwrap();
    assert_eq!(fs::read_dir(&ce).unwrap().count(), 0);
    // destroy removes dirs (and the profile dirs)
    call(&e.client, code::DESTROY_APP_DATA, |p| {
        ns(p, None);
        s(p, PKG);
        p.write_i32(0);
        p.write_i32(FLAG_STORAGE_CE | FLAG_STORAGE_DE);
        p.write_i64(res.ce_data_inode);
    })
    .unwrap();
    assert!(!std::path::Path::new(&ce).exists());
    assert!(!std::path::Path::new(&de).exists());
    assert!(!std::path::Path::new(&format!("{}/misc/profiles/ref/{PKG}", e.root)).exists());
    // an error comes back inside the result; a bad user fails the call with a service specific error
    let mut bad = create_args(FLAG_STORAGE_CE);
    bad.package_name = "bad name".into();
    let mut r = call(&e.client, code::CREATE_APP_DATA, |p| write_create_app_data_args(p, &bad)).unwrap();
    assert_eq!(read_create_app_data_result(&mut r).unwrap().exception_code, EX_ILLEGAL_ARGUMENT);
    let mut bad = create_args(FLAG_STORAGE_CE);
    bad.user_id = -1;
    let err = call(&e.client, code::CREATE_APP_DATA, |p| write_create_app_data_args(p, &bad)).unwrap_err();
    assert_eq!(err.exception_code(), Some(EX_SERVICE_SPECIFIC));
}

fn t_batched_creation_and_sizes_over_binder() {
    let e = env("batch", &[]);
    let mut b = create_args(FLAG_STORAGE_CE | FLAG_STORAGE_DE);
    b.package_name = "com.example.two".into();
    b.app_id = 10124;
    let args = [create_args(FLAG_STORAGE_CE | FLAG_STORAGE_DE), b];
    let mut r = call(&e.client, code::CREATE_APP_DATA_BATCHED, |p| {
        p.write_i32(args.len() as i32);
        for a in &args {
            write_create_app_data_args(p, a);
        }
    })
    .unwrap();
    assert_eq!(r.read_i32().unwrap(), 2);
    for _ in 0..2 {
        assert_eq!(read_create_app_data_result(&mut r).unwrap().exception_code, 0);
    }
    assert_eq!(meta(&format!("{}/user/0/com.example.two", e.root)), (0o700, 10124, 10124));
    // the app has some data and cache (tmpfs reports 0 blocks for directories: use files)
    fs::write(format!("{}/user/0/{PKG}/files.bin", e.root), vec![1u8; 10_000]).unwrap();
    fs::write(format!("{}/user/0/{PKG}/cache/c.bin", e.root), vec![1u8; 10_000]).unwrap();
    // getAppSize([pkg]) -> 6 longs
    let mut r = call(&e.client, code::GET_APP_SIZE, |p| {
        ns(p, None);
        p.write_string_array(Some(&[Some(PKG.to_string())]));
        p.write_i32(0);
        p.write_i32(0);
        p.write_i32(UID as i32);
        p.write_i64_array(Some(&[0]));
        p.write_string_array(Some(&[]));
    })
    .unwrap();
    let v = r.read_i64_array().unwrap().unwrap();
    assert_eq!(v.len(), 6);
    assert_eq!(v[1], 2 * 12288, "data = the two files (3 pages each): {v:?}");
    assert_eq!(v[2], 12288, "cache: {v:?}");
}

fn t_only_system_and_root_may_call() {
    let e = env("perm", &[]);
    for (uid, expect_ok) in [(UID, false), (1000, true), (0, true)] {
        let st = std::process::Command::new(std::env::current_exe().unwrap())
            .env("RB_INSTALLD_CLIENT_DEVICE", &e.dev)
            .env("RB_INSTALLD_CLIENT_UID", uid.to_string())
            .status()
            .unwrap();
        assert_eq!(st.code(), Some(if expect_ok { 0 } else { 10 }), "uid {uid}: {st:?}");
    }
    // the unprivileged one may still call the unprotected methods (checked in the child)
}

/// The re-exec'd client: opens the binder, drops to `uid`, calls setFirstBoot (protected) and
/// isQuotaSupported (not protected).
fn client_child(dev: &str, uid: u32) -> i32 {
    let ps = ProcessState::open(dev, 1).unwrap();
    let svc = get_service(&ps.context_manager(), "installd").unwrap();
    // SAFETY: changing the identity of this (single purpose) process.
    unsafe {
        assert_eq!(libc::setgid(uid), 0);
        assert_eq!(libc::setuid(uid), 0);
    }
    let r = call(&svc, code::SET_FIRST_BOOT, |_| {});
    let denied = matches!(&r, Err(Status::Exception { code: EX_SECURITY, message }) if message == &format!("UID {uid} is not expected UID 1000"));
    let open = call(&svc, code::IS_QUOTA_SUPPORTED, |p| ns(p, None)).is_ok();
    if !open {
        return 11;
    }
    match (r.is_ok(), denied) {
        (true, _) => 0,
        (false, true) => 10,
        (false, false) => 12,
    }
}

fn dexopt_call(e: &Env, a: &DexoptArgs) -> rbbinder::Result<bool> {
    let mut r = call(&e.client, code::DEXOPT, |p| {
        s(p, &a.apk_path);
        p.write_i32(a.uid);
        s(p, &a.package_name);
        s(p, &a.instruction_set);
        p.write_i32(a.dexopt_needed);
        ns(p, a.output_path.as_deref());
        p.write_i32(a.dex_flags);
        s(p, &a.compiler_filter);
        ns(p, a.uuid.as_deref());
        ns(p, a.class_loader_context.as_deref());
        ns(p, a.se_info.as_deref());
        p.write_bool(a.downgrade);
        p.write_i32(a.target_sdk_version);
        ns(p, a.profile_name.as_deref());
        ns(p, a.dex_metadata_path.as_deref());
        ns(p, a.compilation_reason.as_deref());
    })?;
    Ok(r.read_bool().unwrap())
}

fn app_apk(e: &Env) -> String {
    let dir = format!("{}/app/~~rnd/{PKG}-1", e.root);
    fs::create_dir_all(&dir).unwrap();
    let apk = format!("{dir}/base.apk");
    fs::write(&apk, b"PK-not-really").unwrap();
    apk
}

fn dexopt_args(apk: &str) -> DexoptArgs {
    DexoptArgs {
        apk_path: apk.into(),
        uid: UID as i32,
        package_name: PKG.into(),
        instruction_set: "arm64".into(),
        dexopt_needed: DEX2OAT_FROM_SCRATCH,
        output_path: Some(format!("{}/oat", apk.rsplit_once('/').unwrap().0)),
        dex_flags: DEXOPT_BOOTCOMPLETE | DEXOPT_PUBLIC,
        compiler_filter: "speed".into(),
        uuid: None,
        class_loader_context: None,
        se_info: Some("default".into()),
        downgrade: false,
        target_sdk_version: 34,
        profile_name: None,
        dex_metadata_path: None,
        compilation_reason: Some("install".into()),
    }
}

fn t_dexopt_forks_the_tool_as_the_app_with_only_the_files_it_needs() {
    install_tool(&format!("{ART_BIN}/dex2oat32"));
    set_mode("");
    let e = env("dexopt", &[]);
    let apk = app_apk(&e);
    assert_eq!(dexopt_call(&e, &dexopt_args(&apk)).unwrap(), true);
    let odex = apk.replace("base.apk", "oat/arm64/base.odex");
    assert_eq!(meta(&odex), (0o644, 1000, UID));
    assert_eq!(fs::read(odex.replace(".odex", ".vdex")).unwrap(), b"VDEX");
    let report = fs::read_to_string(&odex).unwrap();
    // the child ran as the app, with no capabilities left
    assert!(report.contains(&format!("uid={UID} euid={UID} gid={UID}")), "{report}");
    assert!(report.contains("CapEff: 0000000000000000"), "{report}");
    // only the descriptors named on the command line (plus stdio) were open
    let fds = report.split("fds=[").nth(1).unwrap().split(']').next().unwrap();
    let fds: Vec<i32> = fds.split(", ").map(|x| x.parse().unwrap()).collect();
    let args = report.split("args=").nth(1).unwrap();
    let named: Vec<i32> = args
        .split(' ')
        .filter_map(|a| a.split_once('='))
        .filter(|(k, _)| k.ends_with("-fd") || k.ends_with("fds"))
        .filter_map(|(_, v)| v.parse().ok())
        .filter(|v: &i32| *v >= 0)
        .collect();
    for fd in &fds {
        assert!(*fd <= 2 || named.contains(fd), "leaked fd {fd}; named {named:?}; {report}");
    }
    for n in &named {
        assert!(fds.contains(n), "{n} was not passed: {report}");
    }
    assert!(args.contains("--zip-location=base.apk"), "{report}");
    assert!(args.contains(&format!("--oat-location={odex}")), "{report}");
}

fn t_dexopt_failure_crash_and_cancellation_with_real_children() {
    install_tool(&format!("{ART_BIN}/dex2oat32"));
    let e = env("dexopt2", &[]);
    let apk = app_apk(&e);
    let odex = apk.replace("base.apk", "oat/arm64/base.odex");
    // exit code 3: the raw wait status is the error code
    set_mode("exit:3");
    let err = dexopt_call(&e, &dexopt_args(&apk)).unwrap_err();
    assert_eq!(err, Status::ServiceSpecific { code: 0x300, message: format!("Dex2oat invocation for {apk} failed with 0x0300") });
    assert!(!std::path::Path::new(&odex).exists());
    assert!(!std::path::Path::new(&format!("{odex}.tmp")).exists());
    // a crash
    set_mode("crash");
    let err = dexopt_call(&e, &dexopt_args(&apk)).unwrap_err();
    assert!(matches!(&err, Status::ServiceSpecific { code, .. } if code & 0x7f == libc::SIGABRT), "{err:?}");
    // controlDexOptBlocking kills a running dex2oat: dexopt returns false at once
    set_mode("sleep");
    let client = e.client.clone();
    let t0 = Instant::now();
    let killer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        call(&client, code::CONTROL_DEXOPT_BLOCKING, |p| p.write_bool(true)).unwrap();
    });
    assert_eq!(dexopt_call(&e, &dexopt_args(&apk)).unwrap(), false);
    killer.join().unwrap();
    assert!(t0.elapsed() < Duration::from_secs(20), "{:?}", t0.elapsed());
    assert!(!std::path::Path::new(&format!("{odex}.tmp")).exists());
    assert!(e.installd.is_dexopt_blocked());
    // while blocked, new dexopts complete (false) without running anything
    assert_eq!(dexopt_call(&e, &dexopt_args(&apk)).unwrap(), false);
    // unblock; a working tool succeeds again
    call(&e.client, code::CONTROL_DEXOPT_BLOCKING, |p| p.write_bool(false)).unwrap();
    set_mode("");
    assert_eq!(dexopt_call(&e, &dexopt_args(&apk)).unwrap(), true);
    assert!(std::path::Path::new(&odex).exists());
}

fn t_secondary_dex_with_the_real_analyzer_tool() {
    install_tool(&format!("{ART_BIN}/dex2oat32"));
    install_tool(&format!("{ART_BIN}/dexoptanalyzer"));
    install_tool(&format!("{ART_BIN}/profman"));
    set_mode("");
    let e = env("secdex", &[]);
    // the app and its own dirs
    let ce = format!("{}/user/0/{PKG}", e.root);
    let a = create_args(FLAG_STORAGE_CE);
    let mut r = call(&e.client, code::CREATE_APP_DATA, |p| write_create_app_data_args(p, &a)).unwrap();
    assert_eq!(read_create_app_data_result(&mut r).unwrap().exception_code, 0);
    let dex = format!("{ce}/files/plugin.jar");
    fs::create_dir_all(format!("{ce}/files")).unwrap();
    fs::write(&dex, b"PK").unwrap();
    for p in [format!("{ce}/files"), dex.clone()] {
        std::os::unix::fs::chown(&p, Some(UID), Some(UID)).unwrap();
    }
    let mut args = dexopt_args(&dex);
    args.output_path = None;
    args.dex_flags = DEXOPT_SECONDARY_DEX | DEXOPT_STORAGE_CE | DEXOPT_BOOTCOMPLETE;
    // the "analyzer" exits 1 (from scratch): then dex2oat runs and produces the odex, owned by the app
    assert_eq!(dexopt_call(&e, &args).unwrap(), true);
    let odex = format!("{ce}/files/oat/arm64/plugin.odex");
    assert_eq!(meta(&odex), (0o640, UID, UID));
    assert_eq!(meta(&format!("{ce}/files/oat/arm64")), (0o771, UID, UID));
    // reconcile: still there -> true
    let reconcile = |e: &Env| {
        let mut r = call(&e.client, code::RECONCILE_SECONDARY_DEX_FILE, |p| {
            s(p, &dex);
            s(p, PKG);
            p.write_i32(UID as i32);
            p.write_string_array(Some(&[Some("arm64".to_string())]));
            ns(p, None);
            p.write_i32(FLAG_STORAGE_CE);
        })
        .unwrap();
        r.read_bool().unwrap()
    };
    assert!(reconcile(&e));
    // hash: the sha256 of the file, computed by a child that is the app
    let mut r = call(&e.client, code::HASH_SECONDARY_DEX_FILE, |p| {
        s(p, &dex);
        s(p, PKG);
        p.write_i32(UID as i32);
        ns(p, None);
        p.write_i32(FLAG_STORAGE_CE);
    })
    .unwrap();
    assert_eq!(r.read_byte_array().unwrap().unwrap(), rbinstalld::sha256::sha256(b"PK").to_vec());
    // a file the app cannot read hashes to nothing, not to an error (it is root's)
    let secret = format!("{ce}/files/secret.jar");
    fs::write(&secret, b"top secret").unwrap();
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o600)).unwrap();
    let mut r = call(&e.client, code::HASH_SECONDARY_DEX_FILE, |p| {
        s(p, &secret);
        s(p, PKG);
        p.write_i32(UID as i32);
        ns(p, None);
        p.write_i32(FLAG_STORAGE_CE);
    })
    .unwrap();
    assert_eq!(r.read_byte_array().unwrap().unwrap(), Vec::<u8>::new());
    // the file is deleted: reconcile reports false and removes the compiler artifacts, as the app
    fs::remove_file(&dex).unwrap();
    assert!(!reconcile(&e));
    assert!(!std::path::Path::new(&odex).exists());
    assert!(!std::path::Path::new(&format!("{ce}/files/oat")).exists(), "empty oat dirs removed");
}

fn t_profiles_with_a_real_profman_child() {
    install_tool(&format!("{ART_BIN}/profman"));
    let e = env("prof", &[]);
    let cur = format!("{}/misc/profiles/cur/0/{PKG}", e.root);
    let rf = format!("{}/misc/profiles/ref/{PKG}", e.root);
    fs::create_dir_all(&cur).unwrap();
    fs::create_dir_all(&rf).unwrap();
    fs::write(format!("{cur}/primary.prof"), b"CURRENT").unwrap();
    fs::write(format!("{rf}/primary.prof"), b"REFERENCE").unwrap();
    let merge = |e: &Env| {
        let mut r = call(&e.client, code::MERGE_PROFILES, |p| {
            p.write_i32(UID as i32);
            s(p, PKG);
            s(p, "primary.prof");
        })
        .unwrap();
        r.read_i32().unwrap()
    };
    set_mode("exit:1");
    assert_eq!(merge(&e), PROFILES_ANALYSIS_OPTIMIZE);
    assert_eq!(fs::read(format!("{cur}/primary.prof")).unwrap().len(), 0, "current profiles cleared after a merge");
    set_mode("exit:2");
    assert_eq!(merge(&e), PROFILES_ANALYSIS_DONT_OPTIMIZE_SMALL_DELTA);
    // dump: the child writes into the output descriptor
    set_mode("");
    fs::create_dir_all(format!("{}/misc/profman", e.root)).unwrap();
    let apk = app_apk(&e);
    let mut r = call(&e.client, code::DUMP_PROFILES, |p| {
        p.write_i32(UID as i32);
        s(p, PKG);
        s(p, "primary.prof");
        s(p, &apk);
        p.write_bool(false);
    })
    .unwrap();
    assert!(r.read_bool().unwrap());
    let dump = fs::read_to_string(format!("{}/misc/profman/{PKG}-primary.prof.txt", e.root)).unwrap();
    assert_eq!(dump, format!("DUMP uid={UID}"));
}

fn t_free_cache_over_the_real_filesystem() {
    let e = env("freecache", &[]);
    let a = create_args(FLAG_STORAGE_CE);
    let mut r = call(&e.client, code::CREATE_APP_DATA, |p| write_create_app_data_args(p, &a)).unwrap();
    assert_eq!(read_create_app_data_result(&mut r).unwrap().exception_code, 0);
    let cache = format!("{}/user/0/{PKG}/cache", e.root);
    for (i, name) in ["old", "new"].iter().enumerate() {
        let p = format!("{cache}/{name}");
        fs::write(&p, vec![7u8; 1 << 20]).unwrap();
        // mtimes: old first
        let t = libc::timespec { tv_sec: 1_000 + i as i64 * 1000, tv_nsec: 0 };
        let times = [t, t];
        let c = std::ffi::CString::new(p).unwrap();
        // SAFETY: utimensat with two valid timespecs.
        assert_eq!(unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), times.as_ptr(), 0) }, 0);
    }
    call(&e.client, code::SET_APP_QUOTA, |p| {
        ns(p, None);
        p.write_i32(0);
        p.write_i32(UID as i32);
        p.write_i64(1024); // far over
    })
    .unwrap();
    let free = RealFs.free_bytes(&e.root).unwrap() as i64;
    call(&e.client, code::FREE_CACHE, |p| {
        ns(p, None);
        p.write_i64(free + (1 << 19)); // half a MiB more than now: one file must go
        p.write_i32(FLAG_FREE_CACHE_V2);
    })
    .unwrap();
    assert!(!std::path::Path::new(&format!("{cache}/old")).exists(), "the older file is deleted");
    assert!(std::path::Path::new(&format!("{cache}/new")).exists());
    // asking for more than can be had is a service specific error naming the shortfall
    let err = call(&e.client, code::FREE_CACHE, |p| {
        ns(p, None);
        p.write_i64(i64::MAX / 2);
        p.write_i32(FLAG_FREE_CACHE_V2);
    })
    .unwrap_err();
    assert_eq!(err.exception_code(), Some(EX_SERVICE_SPECIFIC));
}

fn t_fsverity_token_roundtrips_through_the_kernel() {
    let e = env("verity", &[]);
    let pkg_dir = format!("{}/data-files", e.root);
    fs::create_dir_all(&pkg_dir).unwrap();
    let file = format!("{pkg_dir}/base.apk");
    fs::write(&file, vec![1u8; 8192]).unwrap();
    std::os::unix::fs::chown(&file, Some(UID), Some(UID)).unwrap();
    let w = fs::OpenOptions::new().write(true).open(&file).unwrap();
    let mut r = call(&e.client, code::CREATE_FSVERITY_SETUP_AUTH_TOKEN, |p| {
        p.write_i32(1); // non-null parcelable
        p.write_i32(0); // no comm channel
        p.write_file_descriptor(std::os::fd::AsFd::as_fd(&w)).unwrap();
        p.write_i32(UID as i32);
    })
    .unwrap();
    let token = r.read_strong_binder().unwrap().expect("a token");
    assert_eq!(token.interface_descriptor().unwrap(), "android.os.IInstalld.IFsveritySetupAuthToken");
    drop(w);
    // the same file: past the checks, the ioctl answers (tmpfs has no fs-verity: not EPERM-by-check)
    let enable = |path: &str, token: &SpIBinder| {
        let mut r = call(&e.client, code::ENABLE_FSVERITY, |p| {
            p.write_strong_binder(Some(token));
            s(p, path);
            s(p, PKG);
        })
        .unwrap();
        r.read_i32().unwrap()
    };
    let same = enable(&file, &token);
    assert_ne!(same, libc::EPERM, "reached the ioctl (got errno {same})");
    // another file of the app: the stat does not match the token: EPERM, always
    let other = format!("{pkg_dir}/other.apk");
    fs::write(&other, b"x").unwrap();
    assert_eq!(enable(&other, &token), libc::EPERM);
    assert_eq!(enable(&format!("{pkg_dir}/missing"), &token), libc::EPERM);
    // a read-only descriptor cannot get a token
    let ro = fs::File::open(&file).unwrap();
    let err = call(&e.client, code::CREATE_FSVERITY_SETUP_AUTH_TOKEN, |p| {
        p.write_i32(1);
        p.write_i32(0);
        p.write_file_descriptor(std::os::fd::AsFd::as_fd(&ro)).unwrap();
        p.write_i32(UID as i32);
    })
    .unwrap_err();
    assert_eq!(err.exception_code(), Some(EX_SECURITY));
    // a token binder that is not ours (the servicemanager's) is refused
    let err = call(&e.client, code::ENABLE_FSVERITY, |p| {
        p.write_strong_binder(Some(&e.client));
        s(p, &file);
        s(p, PKG);
    })
    .unwrap_err();
    assert_eq!(err.exception_code(), Some(EX_SECURITY));
    // null token
    let err = call(&e.client, code::ENABLE_FSVERITY, |p| {
        p.write_strong_binder(None);
        s(p, &file);
        s(p, PKG);
    })
    .unwrap_err();
    assert_eq!(err.exception_code(), Some(EX_ILLEGAL_ARGUMENT));
}

// ---- the real spawner ----------------------------------------------------------------------------

const TOOL: &str = "/rb-vm/rb-fake-tool";

fn run_job(req: ForkRequest<'_>) -> ForkResult {
    RealSpawner.run(req)
}

fn exec_req<'a>(job: &'a Job, timeout_ms: u64, capture: bool, on_spawn: &'a mut dyn FnMut(i32)) -> ForkRequest<'a> {
    ForkRequest {
        uid: None,
        background: false,
        timeout_ms,
        capture_stdout: capture,
        rlimit_cpu_secs: None,
        work: ChildWork::Exec(job),
        on_spawn,
    }
}

fn t_real_spawner_exit_codes_stdout_and_exec_failures() {
    install_tool(TOOL);
    let mut pid = 0;
    let job = Job { argv: vec![TOOL.into(), "exit".into(), "7".into()], exec_fail_code: 72, ..Default::default() };
    let r = run_job(exec_req(&job, 10_000, false, &mut |p| pid = p));
    assert!(pid > 0);
    assert!(w_exited(r.status) && w_exitstatus(r.status) == 7, "{:x}", r.status);
    // stdout
    let job = Job { argv: vec![TOOL.into(), "echo".into(), "hi".into(), "there".into()], exec_fail_code: 72, ..Default::default() };
    let r = run_job(exec_req(&job, 10_000, true, &mut |_| {}));
    assert_eq!(String::from_utf8_lossy(&r.stdout), "hi there\n");
    // exec of something that is not there: the exec_fail_code
    let job = Job { argv: vec!["/nonexistent/tool".into()], exec_fail_code: 72, ..Default::default() };
    let r = run_job(exec_req(&job, 10_000, false, &mut |_| {}));
    assert_eq!(w_exitstatus(r.status), 72);
}

fn t_real_spawner_timeout_kills_the_child() {
    install_tool(TOOL);
    let job = Job { argv: vec![TOOL.into(), "sleep".into(), "30".into()], exec_fail_code: 72, ..Default::default() };
    let t0 = Instant::now();
    let r = run_job(exec_req(&job, 400, false, &mut |_| {}));
    assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
    assert!(!w_exited(r.status) && w_termsig(r.status) == libc::SIGKILL, "{:x}", r.status);
    // a child that never closes stdout does not hold us either (output capture with a deadline)
    let t0 = Instant::now();
    let r = run_job(exec_req(&job, 400, true, &mut |_| {}));
    assert!(t0.elapsed() < Duration::from_secs(10));
    assert_eq!(w_termsig(r.status), libc::SIGKILL);
}

fn t_real_spawner_kill_from_another_thread() {
    install_tool(TOOL);
    let job = Job { argv: vec![TOOL.into(), "sleep".into(), "30".into()], exec_fail_code: 72, ..Default::default() };
    let t0 = Instant::now();
    let r = run_job(exec_req(&job, 60_000, false, &mut |pid| {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            RealSpawner.kill(pid);
        });
    }));
    assert!(t0.elapsed() < Duration::from_secs(10));
    assert_eq!(w_termsig(r.status), libc::SIGKILL);
}

fn t_real_spawner_passes_only_the_kept_descriptors_and_flocks() {
    install_tool(TOOL);
    let dir = std::env::temp_dir().join(format!("rbinstalld-spawn-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let out = fs::File::create(dir.join("out")).unwrap();
    let other = fs::File::create(dir.join("other")).unwrap(); // CLOEXEC: must not reach the child
    let fd = out.as_raw_fd();
    let job = Job { argv: vec![TOOL.into(), "write-fd".into(), fd.to_string()], keep_fds: vec![fd], exec_fail_code: 72, ..Default::default() };
    let r = run_job(exec_req(&job, 10_000, false, &mut |_| {}));
    assert_eq!(r.status, 0);
    assert_eq!(fs::read(dir.join("out")).unwrap(), b"hello from the child");
    let job = Job { argv: vec![TOOL.into(), "fds".into()], keep_fds: vec![fd], exec_fail_code: 72, ..Default::default() };
    let r = run_job(exec_req(&job, 10_000, true, &mut |_| {}));
    let listing = String::from_utf8_lossy(&r.stdout).to_string();
    assert!(listing.contains(&fd.to_string()), "{listing}");
    assert!(!listing.contains(&other.as_raw_fd().to_string()), "descriptor leaked: {listing}");
    // flock: held through another open file description -> the child exits with kFlock (67)
    let lock_path = dir.join("lock");
    let a = fs::File::create(&lock_path).unwrap();
    let b = fs::File::open(&lock_path).unwrap();
    // SAFETY: flock on our descriptors.
    assert_eq!(unsafe { libc::flock(a.as_raw_fd(), libc::LOCK_EX) }, 0);
    let job = Job { argv: vec![TOOL.into(), "exit".into(), "0".into()], keep_fds: vec![b.as_raw_fd()], flock_fd: Some(b.as_raw_fd()), exec_fail_code: 72 };
    let r = run_job(exec_req(&job, 10_000, false, &mut |_| {}));
    assert_eq!(w_exitstatus(r.status), codes::FLOCK);
    // released: the child gets the lock and runs
    assert_eq!(unsafe { libc::flock(a.as_raw_fd(), libc::LOCK_UN) }, 0);
    let r = run_job(exec_req(&job, 10_000, false, &mut |_| {}));
    assert_eq!(r.status, 0);
    drop((out, other, a, b));
    let _ = fs::remove_dir_all(&dir);
}

fn t_real_spawner_drops_privileges_and_cpu_limits() {
    install_tool(TOOL);
    // a closure run as the app: its identity, no capabilities, cannot open a root-only file
    let dir = std::env::temp_dir().join(format!("rbinstalld-priv-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    let secret = dir.join("secret");
    fs::write(&secret, b"s").unwrap();
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o600)).unwrap();
    let secret_path = secret.to_str().unwrap().to_string();
    let mut body = |ctx: &mut ChildCtx| {
        // SAFETY: plain getters.
        let (u, g, eu) = unsafe { (libc::getuid(), libc::getgid(), libc::geteuid()) };
        let caps = fs::read_to_string("/proc/self/status").unwrap().lines().find(|l| l.starts_with("CapEff")).unwrap().to_string();
        let can_open = fs::File::open(&secret_path).is_ok();
        ctx.out = format!("{u} {g} {eu} {} open={can_open}", caps.replace('\t', " ")).into_bytes();
        ChildAction::Exit(5)
    };
    let r = run_job(ForkRequest {
        uid: Some(UID),
        background: true,
        timeout_ms: 10_000,
        capture_stdout: true,
        rlimit_cpu_secs: None,
        work: ChildWork::Closure(&mut body),
        on_spawn: &mut |_| {},
    });
    assert_eq!(w_exitstatus(r.status), 5);
    assert_eq!(String::from_utf8_lossy(&r.stdout), format!("{UID} {UID} {UID} CapEff: 0000000000000000 open=false"));
    // as root it could
    let mut body = |ctx: &mut ChildCtx| {
        ctx.out = fs::File::open(&secret_path).is_ok().to_string().into_bytes();
        ChildAction::Exit(0)
    };
    let r = run_job(ForkRequest {
        uid: None,
        background: false,
        timeout_ms: 10_000,
        capture_stdout: true,
        rlimit_cpu_secs: None,
        work: ChildWork::Closure(&mut body),
        on_spawn: &mut |_| {},
    });
    assert_eq!(String::from_utf8_lossy(&r.stdout), "true");
    // a closure may also decide to exec (as dexopt's secondary analysis does)
    let mut body = |_: &mut ChildCtx| {
        ChildAction::Exec(Job { argv: vec![TOOL.into(), "exit".into(), "9".into()], exec_fail_code: 72, ..Default::default() })
    };
    let r = run_job(ForkRequest {
        uid: Some(UID),
        background: false,
        timeout_ms: 10_000,
        capture_stdout: false,
        rlimit_cpu_secs: None,
        work: ChildWork::Closure(&mut body),
        on_spawn: &mut |_| {},
    });
    assert_eq!(w_exitstatus(r.status), 9);
    // CPU limit: a busy loop is stopped by SIGXCPU after one CPU second
    let job = Job { argv: vec![TOOL.into(), "busy".into()], exec_fail_code: 72, ..Default::default() };
    let t0 = Instant::now();
    let r = run_job(ForkRequest {
        uid: None,
        background: false,
        timeout_ms: 60_000,
        capture_stdout: false,
        rlimit_cpu_secs: Some(1),
        work: ChildWork::Exec(&job),
        on_spawn: &mut |_| {},
    });
    assert!(t0.elapsed() < Duration::from_secs(30));
    assert!(!w_exited(r.status) && (w_termsig(r.status) == libc::SIGXCPU || w_termsig(r.status) == libc::SIGKILL), "{:x}", r.status);
    // the free function with a plain pid: exit status and timeout
    let _ = fs::remove_dir_all(&dir);
}

fn t_wait_child_with_timeout_directly() {
    // SAFETY: fork of a trivial child.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        // SAFETY: the child exits at once.
        unsafe { libc::_exit(3) };
    }
    assert_eq!(w_exitstatus(wait_child_with_timeout(pid, 5_000)), 3);
    // SAFETY: a child that sleeps in poll(2) forever.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        // SAFETY: pause until killed.
        unsafe {
            libc::pause();
            libc::_exit(0)
        };
    }
    let t0 = Instant::now();
    let st = wait_child_with_timeout(pid, 300);
    assert!(t0.elapsed() < Duration::from_secs(5));
    assert_eq!(w_termsig(st), libc::SIGKILL);
}

fn t_app_ownership_changes_use_real_chown_and_fixup_repairs_gids() {
    let e = env("fixup", &[]);
    let a = create_args(FLAG_STORAGE_CE | FLAG_STORAGE_DE);
    call(&e.client, code::CREATE_APP_DATA, |p| write_create_app_data_args(p, &a)).unwrap();
    let ce = format!("{}/user/0/{PKG}", e.root);
    // an old platform's layout: the cache tree has the app gid
    fs::create_dir_all(format!("{ce}/cache/sub")).unwrap();
    fs::write(format!("{ce}/cache/sub/f"), b"x").unwrap();
    for p in [format!("{ce}/cache"), format!("{ce}/cache/sub"), format!("{ce}/cache/sub/f")] {
        std::os::unix::fs::chown(&p, Some(UID), Some(UID)).unwrap();
    }
    call(&e.client, code::FIXUP_APP_DATA, |p| {
        ns(p, None);
        p.write_i32(0);
    })
    .unwrap();
    assert_eq!(meta(&format!("{ce}/cache")), (0o2771, UID, 20123));
    assert_eq!(meta(&format!("{ce}/cache/sub")), (0o2771, UID, 20123));
    assert_eq!(meta(&format!("{ce}/cache/sub/f")).2, 20123);
    // the app changes id: previousAppId re-owns what it owned
    let mut b = create_args(FLAG_STORAGE_CE | FLAG_STORAGE_DE);
    b.app_id = 10200;
    b.previous_app_id = UID as i32;
    let mut r = call(&e.client, code::CREATE_APP_DATA, |p| write_create_app_data_args(p, &b)).unwrap();
    assert_eq!(read_create_app_data_result(&mut r).unwrap().exception_code, 0);
    assert_eq!(meta(&ce), (0o700, 10200, 10200));
    assert_eq!(meta(&format!("{ce}/cache/sub/f")), (0o644 & meta(&format!("{ce}/cache/sub/f")).0, 10200, 20200));
}

fn t_the_daemon_binary_registers_serves_and_can_restart() {
    let mount = binderfs::sandbox_mount().expect("RB_BINDERFS");
    let dev = binderfs::create_device(&mount, &format!("daemon-{}", std::process::id())).unwrap();
    let sm_ps = ProcessState::open(&dev, 4).unwrap();
    let sm = ServiceManager::new();
    sm_ps.become_context_manager(Arc::new(sm.clone())).unwrap();
    sm_ps.start_thread_pool();
    let client_ps = ProcessState::open(&dev, 2).unwrap();
    client_ps.start_thread_pool(); // death notifications arrive on a looper thread
    let cm = client_ps.context_manager();
    let root = std::env::temp_dir().join(format!("rbinstalld-daemon-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let root_s = root.to_str().unwrap().to_string();
    install_tool("/rbs/bin/rbinstalld");
    let start = || {
        std::process::Command::new("/rbs/bin/rbinstalld")
            .args(["--device", dev.to_str().unwrap(), "--data", &root_s, "--init-layout", "--threads", "4"])
            .spawn()
            .unwrap()
    };
    let wait_for = |want_some: bool| -> Option<SpIBinder> {
        for _ in 0..300 {
            let s = get_service(&cm, "installd");
            if s.is_some() == want_some {
                return s;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("installd {} appear in the servicemanager", if want_some { "did not" } else { "did not disappear: it should not" });
    };
    let mut child = start();
    let svc = wait_for(true).unwrap();
    assert_eq!(svc.interface_descriptor().unwrap(), "android.os.IInstalld");
    // --init-layout made the skeleton; serve a call
    assert_eq!(meta(&format!("{root_s}/user/0")), (0o771, 1000, 1000));
    assert_eq!(meta(&format!("{root_s}/misc/profiles/cur/0")), (0o771, 1000, 1000));
    let a = create_args(FLAG_STORAGE_CE | FLAG_STORAGE_DE);
    let mut r = call(&svc, code::CREATE_APP_DATA, |p| write_create_app_data_args(p, &a)).unwrap();
    assert_eq!(read_create_app_data_result(&mut r).unwrap().exception_code, 0);
    assert_eq!(meta(&format!("{root_s}/user/0/{PKG}")), (0o700, UID, UID));
    // Installer.java connects with linkToDeath and reconnects when installd dies: kill it...
    let died = Arc::new(std::sync::atomic::AtomicBool::new(false));
    struct Recipient(Arc<std::sync::atomic::AtomicBool>);
    impl rbbinder::DeathRecipient for Recipient {
        fn binder_died(&self, _who: &SpIBinder) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    svc.link_to_death(Arc::new(Recipient(died.clone()))).unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    for _ in 0..200 {
        if died.load(std::sync::atomic::Ordering::SeqCst) {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(died.load(std::sync::atomic::Ordering::SeqCst), "death notification delivered");
    assert!(call(&svc, code::SET_FIRST_BOOT, |_| {}).is_err(), "the old binder is dead");
    wait_for(false);
    // ...and the restarted daemon finds the existing data, registers again and serves
    let mut child = start();
    let svc = wait_for(true).unwrap();
    let mut r = call(&svc, code::CREATE_APP_DATA, |p| write_create_app_data_args(p, &a)).unwrap();
    assert_eq!(read_create_app_data_result(&mut r).unwrap().exception_code, 0);
    child.kill().unwrap();
    child.wait().unwrap();
    // wrong usage: unknown option, unreadable device
    let st = std::process::Command::new("/rbs/bin/rbinstalld").arg("--bogus").status().unwrap();
    assert_eq!(st.code(), Some(2));
    let st = std::process::Command::new("/rbs/bin/rbinstalld")
        .args(["--device", "/nonexistent/binder", "--data", &root_s])
        .status()
        .unwrap();
    assert_eq!(st.code(), Some(1));
    let _ = fs::remove_dir_all(&root);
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

/// The real thing: a real `dex2oat64` of the Android 16 image compiles a hello-world dex into an
/// `.odex`/`.vdex` through the whole installd stack (binder call, oat dirs, fds, dropped privileges).
///
/// Needs the Android rootfs disk image of `tools/android/smoke.sh` mounted by the rig at `/mnt/data`
/// plus `/rbs/{hello.jar,properties,classpaths.env}`: run it with
/// `crates/rbinstalld/tests/real-dex2oat.sh` (it builds the test and starts the VM with those
/// arguments). Without `RB_REAL_DEX2OAT=1` the test only prints that it was skipped.
fn t_a_real_dex2oat_when_an_android_rootfs_is_available() {
    if std::env::var("RB_REAL_DEX2OAT").as_deref() != Ok("1") {
        println!("    skipped (run crates/rbinstalld/tests/real-dex2oat.sh: needs the Android rootfs disk image)");
        return;
    }
    // --- the Android userland in the guest root: bind the image's trees where bionic expects them
    assert!(fs::symlink_metadata("/mnt/data/system/bin/linker64").is_ok(), "the android-root.ext4 disk is not at /mnt/data");
    for d in ["system", "apex", "system_ext", "product", "vendor"] {
        bind_mount(&format!("/mnt/data/{d}"), &format!("/{d}"));
    }
    bind_mount("/rbs/properties", "/dev/__properties__");
    // a logd stand-in: ART and bionic tools are silent without a listener on /dev/socket/logdw
    fs::create_dir_all("/dev/socket").unwrap();
    let logd = std::os::unix::net::UnixDatagram::bind("/dev/socket/logdw").unwrap();
    fs::set_permissions("/dev/socket/logdw", fs::Permissions::from_mode(0o666)).unwrap();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = logd.recv(&mut buf) {
            // header: id(1) tid(2) sec(4) nsec(4); then priority(1) tag\0 message\0
            if n > 12 && std::env::var_os("RB_INSTALLD_TRACE").is_some() {
                let body = &buf[12..n];
                let text: Vec<u8> = body.iter().map(|b| if *b == 0 { b' ' } else { *b }).collect();
                eprintln!("[logd] {}", String::from_utf8_lossy(&text[1..]).trim_end());
            }
        }
    });
    fs::create_dir_all("/linkerconfig").unwrap();
    let lc = std::process::Command::new("/apex/com.android.runtime/bin/linkerconfig")
        .args(["--target", "/linkerconfig"])
        .output()
        .unwrap();
    assert!(lc.status.success(), "linkerconfig: {}", String::from_utf8_lossy(&lc.stderr));

    let e = env(
        "realdex",
        &[
            ("ro.product.cpu.abilist64", "x86_64"),
            ("dalvik.vm.dex2oat64.enabled", "true"),
            ("dalvik.vm.isa.x86_64.variant", "x86_64"),
            ("dalvik.vm.isa.x86_64.features", "default"),
        ],
    );
    // the environment dex2oat and ART read (what init.environ.rc sets)
    // SAFETY: no other thread reads the environment concurrently in this test process (the binder
    // threads do not).
    unsafe {
        std::env::set_var("ANDROID_ROOT", "/system");
        std::env::set_var("ANDROID_DATA", &e.root);
        std::env::set_var("ANDROID_ART_ROOT", "/apex/com.android.art");
        std::env::set_var("ANDROID_I18N_ROOT", "/apex/com.android.i18n");
        std::env::set_var("ANDROID_TZDATA_ROOT", "/apex/com.android.tzdata");
        std::env::set_var("ANDROID_STORAGE", "/storage");
    }
    // --- a boot image, made by the real dex2oat (as odrefresh would at first boot)
    let cp_env = fs::read_to_string("/rbs/classpaths.env").unwrap();
    let jars = cp_env.lines().find_map(|l| l.strip_prefix("export DEX2OATBOOTCLASSPATH ")).expect("DEX2OATBOOTCLASSPATH").trim().to_string();
    // BOOTCLASSPATH & co: ART takes its boot class path from these when no -Xbootclasspath is given
    for l in cp_env.lines().filter_map(|l| l.strip_prefix("export ")) {
        if let Some((k, v)) = l.split_once(' ') {
            // SAFETY: as above, nothing reads the environment concurrently.
            unsafe { std::env::set_var(k, v.trim()) };
        }
    }
    let img_dir = format!("{}/dalvik-cache/x86_64", e.root);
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
    assert!(out.status.success(), "(RB_INSTALLD_TRACE=1 shows ART's log) boot image: {:?}\n{}", out.status, String::from_utf8_lossy(&out.stderr));
    println!("    boot image built in {:?}", t0.elapsed());
    // the property installd reads to pass `--boot-image=`
    e.installd.set_property("dalvik.vm.boot-image", &format!("{}/dalvik-cache/boot.art", e.root));

    // --- the app: a d8-built classes.dex in an "apk" (zip)
    let dir = format!("{}/app/~~rnd/{PKG}-1", e.root);
    fs::create_dir_all(&dir).unwrap();
    fs::copy("/rbs/hello.jar", format!("{dir}/base.apk")).unwrap();
    let mut a = dexopt_args(&format!("{dir}/base.apk"));
    a.instruction_set = "x86_64".into();
    a.compiler_filter = "speed".into();
    let t0 = Instant::now();
    assert_eq!(dexopt_call(&e, &a).unwrap(), true);
    println!("    dexopt (speed) took {:?}", t0.elapsed());
    let odex = format!("{dir}/oat/x86_64/base.odex");
    let vdex = format!("{dir}/oat/x86_64/base.vdex");
    assert_eq!(meta(&odex), (0o644, 1000, UID));
    let o = fs::read(&odex).unwrap();
    assert_eq!(&o[..4], b"\x7fELF", "an oat file is an ELF");
    assert!(o.windows(4).any(|w| w == b"oat\n"), "oat magic inside");
    assert_eq!(&fs::read(&vdex).unwrap()[..4], b"vdex");
    // oatdump agrees that it is a valid oat file for our dex
    let dump = std::process::Command::new("/apex/com.android.art/bin/oatdump")
        .args([&format!("--oat-file={odex}"), "--header-only"])
        .env("LD_LIBRARY_PATH", "")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&dump.stdout).to_string() + &String::from_utf8_lossy(&dump.stderr);
    println!("    oatdump --header-only: {}", text.lines().filter(|l| !l.contains("[logd]")).take(12).collect::<Vec<_>>().join(" | "));
    assert!(dump.status.success(), "oatdump: {text}");
    assert!(text.contains("compiler-filter") || text.contains("Compiler filter") || text.contains("compiler_filter"), "oatdump: {text}");
    assert!(text.contains("speed"), "{text}");
    // a second dexopt with the filter "verify" replaces the artifacts (backup + commit path)
    a.compiler_filter = "verify".into();
    assert_eq!(dexopt_call(&e, &a).unwrap(), true);
    assert!(fs::metadata(&odex).unwrap().len() > 0);
    assert!(!std::path::Path::new(&format!("{odex}.backup")).exists());
}

// =============================================================================================
// runner
// =============================================================================================

fn main() {
    let argv0 = std::env::args().next().unwrap_or_default();
    match argv0.rsplit('/').next().unwrap_or("") {
        "dex2oat32" | "dex2oat64" => std::process::exit(fake_dex2oat()),
        "profman" => std::process::exit(fake_profman()),
        "dexoptanalyzer" => std::process::exit(fake_analyzer()),
        "rb-fake-tool" => std::process::exit(fake_tool()),
        // the daemon itself: this binary linked with the library, started under its own name
        "rbinstalld" => std::process::exit(rbinstalld::daemon::run(std::env::args().skip(1).collect())),
        _ => {}
    }
    if let Ok(dev) = std::env::var("RB_INSTALLD_CLIENT_DEVICE") {
        let uid: u32 = std::env::var("RB_INSTALLD_CLIENT_UID").unwrap().parse().unwrap();
        std::process::exit(client_child(&dev, uid));
    }

    let tests: &[(&str, fn())] = &[
        ("service_is_registered_and_pingable", t_service_is_registered_and_pingable),
        ("the_daemon_binary_registers_serves_and_can_restart", t_the_daemon_binary_registers_serves_and_can_restart),
        ("create_clear_destroy_app_data_on_the_real_filesystem", t_create_clear_destroy_app_data_on_the_real_filesystem),
        ("batched_creation_and_sizes_over_binder", t_batched_creation_and_sizes_over_binder),
        ("only_system_and_root_may_call", t_only_system_and_root_may_call),
        ("dexopt_forks_the_tool_as_the_app_with_only_the_files_it_needs", t_dexopt_forks_the_tool_as_the_app_with_only_the_files_it_needs),
        ("dexopt_failure_crash_and_cancellation_with_real_children", t_dexopt_failure_crash_and_cancellation_with_real_children),
        ("secondary_dex_with_the_real_analyzer_tool", t_secondary_dex_with_the_real_analyzer_tool),
        ("profiles_with_a_real_profman_child", t_profiles_with_a_real_profman_child),
        ("free_cache_over_the_real_filesystem", t_free_cache_over_the_real_filesystem),
        ("fsverity_token_roundtrips_through_the_kernel", t_fsverity_token_roundtrips_through_the_kernel),
        ("real_spawner_exit_codes_stdout_and_exec_failures", t_real_spawner_exit_codes_stdout_and_exec_failures),
        ("real_spawner_timeout_kills_the_child", t_real_spawner_timeout_kills_the_child),
        ("real_spawner_kill_from_another_thread", t_real_spawner_kill_from_another_thread),
        ("real_spawner_passes_only_the_kept_descriptors_and_flocks", t_real_spawner_passes_only_the_kept_descriptors_and_flocks),
        ("real_spawner_drops_privileges_and_cpu_limits", t_real_spawner_drops_privileges_and_cpu_limits),
        ("wait_child_with_timeout_directly", t_wait_child_with_timeout_directly),
        ("app_ownership_changes_use_real_chown_and_fixup_repairs_gids", t_app_ownership_changes_use_real_chown_and_fixup_repairs_gids),
        ("a_real_dex2oat_when_an_android_rootfs_is_available", t_a_real_dex2oat_when_an_android_rootfs_is_available),
    ];
    let filters: Vec<String> = std::env::args().skip(1).filter(|a| !a.starts_with('-')).collect();
    let mut failed = vec![];
    let mut ran = 0;
    println!("running {} tests", tests.len());
    for (name, f) in tests {
        if !filters.is_empty() && !filters.iter().any(|x| name.contains(x.as_str())) {
            continue;
        }
        ran += 1;
        print!("test {name} ... ");
        use std::io::Write;
        let _ = std::io::stdout().flush();
        match std::panic::catch_unwind(f) {
            Ok(()) => println!("ok"),
            Err(_) => {
                println!("FAILED");
                failed.push(*name);
            }
        }
    }
    println!("\ntest result: {}. {} run; {} failed", if failed.is_empty() { "ok" } else { "FAILED" }, ran, failed.len());
    if !failed.is_empty() {
        println!("failures: {failed:?}");
        std::process::exit(1);
    }
    // the binder threads of the environments are still running: leave at once
    std::process::exit(0);
}
