//! dexopt, profiles, secondary dex handling. The command lines are golden; the flows run against
//! the real filesystem of a temp dir (they need real descriptors and `chown`: the test runner is
//! the root VM of tools/vm) with a fake dex2oat/profman that writes to the descriptors it is given.

use std::os::fd::RawFd;
use std::sync::{Arc, Mutex, OnceLock};

use rbbinder::status::*;
use rbinstalld::dexopt::*;
use rbinstalld::exec::*;
use rbinstalld::fs::{Fs, MemFs, RealFs};
use rbinstalld::layout::Layout;
use rbinstalld::profiles::{build_profman_args, ProfmanParams};
use rbinstalld::props::{MapProps, Properties};
use rbinstalld::types::*;
use rbinstalld::zipscan::build_stored_zip;
use rbinstalld::Installd;

const PKG: &str = "com.example.app";
const UID: u32 = 10123;

// ---- command line golden tests -----------------------------------------------------------------

fn base_params() -> Dex2oatParams {
    Dex2oatParams {
        output_oat_fd: 7,
        output_oat_path: "/data/app/~~r/com.example.app-1/oat/arm64/base.odex".into(),
        output_vdex_fd: 8,
        output_image_fd: -1,
        input_dex_fd: 6,
        input_dex_path: "/data/app/~~r/com.example.app-1/base.apk".into(),
        input_vdex_fd: -1,
        dex_metadata_fd: -1,
        profile_fd: -1,
        swap_fd: -1,
        class_loader_context: None,
        class_loader_context_fds: String::new(),
        instruction_set: "arm64".into(),
        compiler_filter: Some("speed-profile".into()),
        debuggable: false,
        post_bootcomplete: true,
        for_restore: false,
        target_sdk_version: 34,
        enable_hidden_api_checks: false,
        generate_compact_dex: true,
        use_jitzygote: false,
        background_job_compile: false,
        compilation_reason: Some("install".into()),
    }
}

fn device_props() -> MapProps {
    MapProps::from_pairs(&[
        ("dalvik.vm.boot-image", "/system/framework/boot.art:/system/framework/boot-framework.art"),
        ("dalvik.vm.appimageformat", "lz4"),
        ("dalvik.vm.isa.arm64.features", "default"),
        ("dalvik.vm.isa.arm64.variant", "cortex-a75"),
        ("dalvik.vm.dex2oat-threads", "4"),
        ("dalvik.vm.boot-dex2oat-threads", "8"),
        ("dalvik.vm.dex2oat-Xms", "64m"),
        ("dalvik.vm.dex2oat-Xmx", "512m"),
        ("dalvik.vm.dex2oat-max-image-block-size", "524288"),
        ("dalvik.vm.dex2oat-very-large", "104857600"),
        ("dalvik.vm.dex2oat-resolve-startup-strings", "true"),
    ])
}

#[test]
fn the_dex2oat_command_line_of_a_typical_install() {
    let args = build_dex2oat_args("/apex/com.android.art/bin/dex2oat64", &base_params(), &device_props());
    let expect = [
        "/apex/com.android.art/bin/dex2oat64",
        "--boot-image=/system/framework/boot.art:/system/framework/boot-framework.art",
        "--zip-fd=6",
        "--zip-location=base.apk",
        "--oat-fd=7",
        "--oat-location=/data/app/~~r/com.example.app-1/oat/arm64/base.odex",
        "--input-vdex-fd=-1",
        "--output-vdex-fd=8",
        "--classpath-dir=/data/app/~~r/com.example.app-1",
        "--instruction-set=arm64",
        "--instruction-set-features=default",
        "--instruction-set-variant=cortex-a75",
        "--compiler-filter=speed-profile",
        "--compilation-reason=install",
        "--max-image-block-size=524288",
        "--very-large-app-threshold=104857600",
        "--resolve-startup-const-strings=true",
        "--runtime-arg",
        "-Xdeny-art-apex-data-files",
        "--runtime-arg",
        "-Xtarget-sdk-version:34",
        "-j4",
        "--runtime-arg",
        "-Xms64m",
        "--runtime-arg",
        "-Xmx512m",
    ];
    assert_eq!(args, expect);
}

#[test]
fn compact_dex_is_off_unless_asked_for_and_never_with_an_in_place_vdex_update() {
    let mut p = base_params();
    p.generate_compact_dex = false;
    let a = build_dex2oat_args("d", &p, &MapProps::new());
    assert!(a.contains(&"--compact-dex-level=none".to_string()));
    let mut p = base_params();
    p.input_vdex_fd = 8; // the same descriptor as the output: in-place update
    assert!(build_dex2oat_args("d", &p, &MapProps::new()).contains(&"--compact-dex-level=none".to_string()));
    let mut p = base_params();
    p.input_vdex_fd = 9;
    let a = build_dex2oat_args("d", &p, &MapProps::new());
    assert!(!a.contains(&"--compact-dex-level=none".to_string()));
    assert!(a.contains(&"--input-vdex-fd=9".to_string()));
}

#[test]
fn optional_files_each_add_their_flag() {
    let mut p = base_params();
    p.output_image_fd = 9;
    p.dex_metadata_fd = 10;
    p.profile_fd = 11;
    p.swap_fd = 12;
    p.class_loader_context = Some("PCL[a.jar];PCL[b.jar]".into());
    p.class_loader_context_fds = "13:14".into();
    let a = build_dex2oat_args("d", &p, &device_props());
    for want in [
        "--app-image-fd=9",
        "--image-format=lz4",
        "--dm-fd=10",
        "--profile-file-fd=11",
        "--swap-fd=12",
        "--class-loader-context=PCL[a.jar];PCL[b.jar]",
        "--class-loader-context-fds=13:14",
    ] {
        assert!(a.contains(&want.to_string()), "{want} in {a:?}");
    }
    // order: app image fd then its format; the file flags come before the compiler config
    let pos = |s: &str| a.iter().position(|x| x == s).unwrap();
    assert!(pos("--app-image-fd=9") + 1 == pos("--image-format=lz4"));
    assert!(pos("--swap-fd=12") < pos("--classpath-dir=/data/app/~~r/com.example.app-1"));
    assert!(pos("--class-loader-context-fds=13:14") < pos("--instruction-set=arm64"));
}

#[test]
fn threads_and_cpu_set_depend_on_boot_state_and_purpose() {
    let props = MapProps::from_pairs(&[
        ("dalvik.vm.boot-dex2oat-threads", "8"),
        ("dalvik.vm.dex2oat-threads", "4"),
        ("dalvik.vm.restore-dex2oat-threads", "6"),
        ("dalvik.vm.background-dex2oat-threads", "2"),
        ("dalvik.vm.boot-dex2oat-cpu-set", "0-7"),
        ("dalvik.vm.dex2oat-cpu-set", "4-7"),
        ("dalvik.vm.background-dex2oat-cpu-set", "0-3"),
    ]);
    let get = |post: bool, restore: bool, bg: bool| {
        let mut p = base_params();
        p.post_bootcomplete = post;
        p.for_restore = restore;
        p.background_job_compile = bg;
        let a = build_dex2oat_args("d", &p, &props);
        let find = |pre: &str| a.iter().find(|x| x.starts_with(pre)).cloned();
        (find("-j"), find("--cpu-set="))
    };
    assert_eq!(get(false, false, false), (Some("-j8".into()), Some("--cpu-set=0-7".into())));
    assert_eq!(get(true, false, false), (Some("-j4".into()), Some("--cpu-set=4-7".into())));
    assert_eq!(get(true, false, true), (Some("-j2".into()), Some("--cpu-set=0-3".into())));
    // restore: its own threads; no restore cpu set: falls back to the plain one
    assert_eq!(get(true, true, false), (Some("-j6".into()), Some("--cpu-set=4-7".into())));
    // background without its own property falls back to the plain one
    let only_plain = MapProps::from_pairs(&[("dalvik.vm.dex2oat-threads", "4")]);
    let mut p = base_params();
    p.background_job_compile = true;
    assert!(build_dex2oat_args("d", &p, &only_plain).contains(&"-j4".to_string()));
}

#[test]
fn debug_hidden_api_jit_zygote_and_extra_flags() {
    let props = MapProps::from_pairs(&[
        ("dalvik.vm.always_debuggable", "1"),
        ("debug.generate-debug-info", "true"),
        ("dalvik.vm.dex2oat-minidebuginfo", "true"),
        ("odsign.verification.success", "1"),
        ("ro.config.low_ram", "true"),
        ("dalvik.vm.boot-image", "/x.art"),
        ("persist.device_config.runtime.dex2oat_resolve_startup_strings", "false"),
        ("dalvik.vm.dex2oat-resolve-startup-strings", "true"),
        ("dalvik.vm.dex2oat-flags", "--debug-info=foo --abort-after-compiled-methods=1"),
    ]);
    let mut p = base_params();
    p.use_jitzygote = true;
    p.enable_hidden_api_checks = true;
    p.target_sdk_version = 0;
    p.compilation_reason = None;
    let a = build_dex2oat_args("d", &p, &props);
    assert_eq!(a[1], "--force-jit-zygote", "no boot image with JIT zygote");
    assert!(!a.iter().any(|x| x.starts_with("--boot-image")));
    for want in ["--debuggable", "--generate-debug-info", "--generate-mini-debug-info", "--compile-individually"] {
        assert!(a.contains(&want.to_string()), "{want}");
    }
    assert!(!a.contains(&"-Xdeny-art-apex-data-files".to_string()), "odsign verified the artifacts");
    assert!(!a.iter().any(|x| x.starts_with("-Xtarget-sdk-version")), "0 = none");
    assert!(!a.iter().any(|x| x.starts_with("--compilation-reason")));
    let i = a.iter().position(|x| x == "-Xhidden-api-policy:enabled").unwrap();
    assert_eq!(a[i - 1], "--runtime-arg");
    // the device config property wins over the system property for resolve-startup-strings
    assert!(a.contains(&"--resolve-startup-const-strings=false".to_string()));
    // the free-form flags come last
    assert_eq!(&a[a.len() - 2..], ["--debug-info=foo", "--abort-after-compiled-methods=1"]);
}

#[test]
fn the_dexoptanalyzer_and_profman_command_lines() {
    let props = MapProps::from_pairs(&[
        ("dalvik.vm.bgdexopt.new-classes-percent", "2"),
        ("dalvik.vm.bgdexopt.new-methods-percent", "500"),
    ]);
    let a = build_dexoptanalyzer_args(
        "/apex/com.android.art/bin/dexoptanalyzer",
        "/data/user/0/a.b/x.jar",
        5,
        4,
        3,
        "arm64",
        "speed",
        2,
        true,
        Some("PCL[y.jar]"),
        "9",
        &MapProps::new(),
    );
    assert_eq!(
        a,
        [
            "/apex/com.android.art/bin/dexoptanalyzer",
            "--dex-file=/data/user/0/a.b/x.jar",
            "--isa=arm64",
            "--compiler-filter=speed",
            "--oat-fd=4",
            "--vdex-fd=5",
            "--zip-fd=3",
            "--profile-analysis-result=2",
            "--downgrade",
            "--class-loader-context=PCL[y.jar]",
            "--class-loader-context-fds=9",
            "--runtime-arg",
            "-Xdeny-art-apex-data-files",
        ]
    );
    assert_eq!(
        build_flatten_context_args("/b", "PCL[a]"),
        ["/b", "--flatten-class-loader-context", "--class-loader-context=PCL[a]"]
    );
    // merge
    let p = ProfmanParams { reference_profile_fd: 4, profile_fds: vec![5, 6], ..Default::default() };
    assert_eq!(
        build_profman_args("/apex/com.android.art/bin/profman", &p, &props),
        [
            "/apex/com.android.art/bin/profman",
            "--reference-profile-file-fd=4",
            "--profile-file-fd=5",
            "--profile-file-fd=6",
            "--min-new-classes-percent-change=2",
        ],
        "a percent above 100 is not passed"
    );
    // dump
    let p = ProfmanParams {
        reference_profile_fd: -1,
        profile_fds: vec![5],
        apk_fds: vec![6],
        dex_locations: vec!["base.apk".into()],
        dump: Some((true, 7)),
        ..Default::default()
    };
    assert_eq!(
        build_profman_args("p", &p, &MapProps::new()),
        ["p", "--dump-classes-and-methods", "--dump-output-to-fd=7", "--profile-file-fd=5", "--apk-fd=6", "--dex-location=base.apk"]
    );
    // copy and update, snapshots
    let p = ProfmanParams {
        reference_profile_fd: 4,
        profile_fds: vec![5],
        apk_fds: vec![6],
        dex_locations: vec!["/data/app/x/base.apk".into()],
        copy_and_update: true,
        ..Default::default()
    };
    assert!(build_profman_args("p", &p, &MapProps::new()).contains(&"--copy-and-update-profile-key".to_string()));
    let p = ProfmanParams { reference_profile_fd: 4, for_snapshot: true, for_boot_image: true, ..Default::default() };
    let a = build_profman_args("p", &p, &MapProps::new());
    assert_eq!(&a[a.len() - 2..], ["--force-merge", "--boot-image-merge"]);
}

#[test]
fn the_debug_binary_is_chosen_only_for_debug_runtimes_or_non_release_debuggable_background_jobs() {
    let s = |bg, rt, rel, dbg, exists| select_execution_binary("/b", "/bd", bg, rt, rel, dbg, exists);
    assert_eq!(s(false, false, true, false, true), "/b");
    assert_eq!(s(false, true, true, false, true), "/bd", "libartd runtime");
    assert_eq!(s(false, true, true, false, false), "/b", "...only if the binary exists");
    assert_eq!(s(true, false, false, true, true), "/bd", "bg job on a debuggable, non-release build");
    assert_eq!(s(true, false, true, true, true), "/b", "release candidates keep the plain one");
    assert_eq!(s(false, false, false, true, true), "/b", "not a background job");
}

#[test]
fn error_text_of_a_failed_dex2oat() {
    assert_eq!(format_dexopt_error(exited(1), "/a.apk"), "Dex2oat invocation for /a.apk failed with 0x0100");
    assert_eq!(format_dexopt_error(exited(codes::FLOCK), "/a.apk"), "Dex2oat invocation for /a.apk failed: flock");
    assert_eq!(format_dexopt_error(exited(codes::DEX2OAT_EXEC), "/a.apk"), "Dex2oat invocation for /a.apk failed: exec(dex2oat)");
    assert_eq!(format_dexopt_error(signaled(11), "/a.apk"), "Dex2oat invocation for /a.apk failed with 0x000b");
    assert_eq!(secondary_analyzer_result("/x", 0), Ok(NO_DEXOPT_NEEDED));
    assert_eq!(secondary_analyzer_result("/x", 1), Ok(DEX2OAT_FROM_SCRATCH));
    assert_eq!(secondary_analyzer_result("/x", 4), Ok(-DEX2OAT_FOR_BOOT_IMAGE));
    assert_eq!(secondary_analyzer_result("/x", 5), Ok(-DEX2OAT_FOR_FILTER));
    assert_eq!(secondary_analyzer_result("/x", 205), Ok(NO_DEXOPT_NEEDED));
    for bad in [2, 3, 200, 201, 202, 203, 204, 99] {
        assert!(secondary_analyzer_result("/x", bad).is_err(), "{bad}");
    }
}

// ---- real flows with fake tools ----------------------------------------------------------------

struct Dev {
    root: String,
    d: Arc<Installd>,
    dex: Arc<FakeSpawner>,
    prof: Arc<FakeSpawner>,
    props: Arc<MapProps>,
}

fn tmp(name: &str) -> String {
    let d = std::env::temp_dir().join(format!("rbinstalld-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.to_str().unwrap().to_string()
}

fn write_fd(fd: RawFd, data: &[u8]) {
    // SAFETY: writing to a descriptor the job handed us.
    let n = unsafe { libc::write(fd, data.as_ptr().cast(), data.len()) };
    assert_eq!(n as usize, data.len());
}

fn flag_fd(argv: &[String], flag: &str) -> Option<RawFd> {
    argv.iter().find_map(|a| a.strip_prefix(flag)).and_then(|v| v.parse().ok())
}

/// A "dex2oat" that writes ODEX / VDEX / ART into the descriptors it is given.
fn fake_dex2oat(job: &Job) -> WaitStatus {
    if let Some(fd) = flag_fd(&job.argv, "--oat-fd=") {
        write_fd(fd, b"ODEX");
    }
    if let Some(fd) = flag_fd(&job.argv, "--output-vdex-fd=") {
        write_fd(fd, b"VDEX");
    }
    if let Some(fd) = flag_fd(&job.argv, "--app-image-fd=") {
        write_fd(fd, b"ART");
    }
    exited(0)
}

fn dev_with(name: &str, dex: Arc<FakeSpawner>, prof: Arc<FakeSpawner>) -> Dev {
    let root = tmp(name);
    let props = Arc::new(MapProps::new());
    let d = Arc::new(Installd::new(Layout::new(&root), Arc::new(RealFs), props.clone(), dex.clone(), prof.clone()));
    d.init_layout(0).unwrap();
    Dev { root, d, dex, prof, props }
}

fn dev(name: &str) -> Dev {
    dev_with(name, Arc::new(FakeSpawner::with(fake_dex2oat)), Arc::new(FakeSpawner::ok()))
}

impl Dev {
    fn p(&self, rel: &str) -> String {
        format!("{}/{rel}", self.root)
    }
    fn apk(&self) -> String {
        let dir = self.p(&format!("app/~~rnd/{PKG}-1"));
        std::fs::create_dir_all(&dir).unwrap();
        let apk = format!("{dir}/base.apk");
        std::fs::write(&apk, b"PK-not-really").unwrap();
        apk
    }
    fn args(&self, apk: &str) -> DexoptArgs {
        DexoptArgs {
            apk_path: apk.into(),
            uid: UID as i32,
            package_name: PKG.into(),
            instruction_set: "arm64".into(),
            dexopt_needed: DEX2OAT_FROM_SCRATCH,
            output_path: Some(format!("{}/oat", apk.rsplit_once('/').unwrap().0)),
            dex_flags: DEXOPT_BOOTCOMPLETE,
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
    fn meta(&self, path: &str) -> (u32, u32, u32) {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::metadata(path).unwrap_or_else(|e| panic!("{path}: {e}"));
        (m.mode() & 0o7777, m.uid(), m.gid())
    }
}

impl Drop for Dev {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn dexopt_writes_odex_and_vdex_with_the_right_owner_and_mode() {
    let v = dev("dexopt1");
    let apk = v.apk();
    let a = v.args(&apk);
    assert_eq!(v.d.dexopt(&a), Ok(true));
    let oat = apk.replace("base.apk", "oat/arm64/base.odex");
    assert_eq!(std::fs::read(&oat).unwrap(), b"ODEX");
    assert_eq!(std::fs::read(oat.replace(".odex", ".vdex")).unwrap(), b"VDEX");
    // primary artifacts belong to system, the group is the app, private unless DEXOPT_PUBLIC
    assert_eq!(v.meta(&oat), (0o640, 1000, UID));
    assert_eq!(v.meta(&oat.replace(".odex", ".vdex")), (0o640, 1000, UID));
    // the oat dir came from createOatDirs: system:install 0771
    assert_eq!(v.meta(&apk.replace("base.apk", "oat/arm64")), (0o771, 1000, 1012));
    // no work or backup files are left
    for e in std::fs::read_dir(apk.replace("base.apk", "oat/arm64")).unwrap() {
        let n = e.unwrap().file_name().into_string().unwrap();
        assert!(n == "base.odex" || n == "base.vdex", "{n}");
    }
    // the fake saw exactly one job, exec'd as the app, with the files kept open and flock on the oat
    let jobs = v.dex.jobs();
    assert_eq!(jobs.len(), 1);
    let j = &jobs[0];
    assert_eq!(j.argv[0], "/apex/com.android.art/bin/dex2oat32", "32-bit unless dalvik.vm.dex2oat64.enabled");
    assert!(j.argv.contains(&format!("--oat-location={oat}")));
    assert!(j.argv.contains(&"--zip-location=base.apk".to_string()));
    assert!(j.argv.contains(&"--compiler-filter=speed".to_string()));
    assert!(j.argv.contains(&"--input-vdex-fd=-1".to_string()), "from scratch");
    assert!(j.argv.contains(&"--compilation-reason=install".to_string()));
    assert_eq!(j.flock_fd, flag_fd(&j.argv, "--oat-fd="));
    assert_eq!(j.exec_fail_code, codes::DEX2OAT_EXEC);
    for f in ["--zip-fd=", "--oat-fd=", "--output-vdex-fd="] {
        assert!(j.keep_fds.contains(&flag_fd(&j.argv, f).unwrap()), "{f}");
    }
    assert_eq!(v.dex.requests(), vec![(Some(UID), true)], "uid dropped; BOOTCOMPLETE = background priority");
}

#[test]
fn public_dexopt_makes_the_artifacts_world_readable() {
    let v = dev("dexopt-public");
    let apk = v.apk();
    let mut a = v.args(&apk);
    a.dex_flags |= DEXOPT_PUBLIC;
    v.d.dexopt(&a).unwrap();
    assert_eq!(v.meta(&apk.replace("base.apk", "oat/arm64/base.odex")), (0o644, 1000, UID));
}

#[test]
fn dexopt_uses_the_dalvik_cache_without_an_output_path() {
    let v = dev("dexopt-cache");
    let apk = v.apk();
    let mut a = v.args(&apk);
    a.output_path = None;
    v.d.dexopt(&a).unwrap();
    let mangled = apk.replace('/', "@");
    let odex = v.p(&format!("dalvik-cache/arm64{}@classes.dex", mangled.replacen('@', "/", 1)));
    let _ = odex;
    // <data>/dalvik-cache/arm64/<path with '/' -> '@'>@classes.dex, and its vdex next to it
    let want = Layout::new(&v.root).create_cache_path(&apk, "arm64").unwrap();
    assert_eq!(std::fs::read(&want).unwrap(), b"ODEX");
    assert_eq!(std::fs::read(want.replace("classes.dex", "classes.vdex")).unwrap(), b"VDEX");
    assert!(v.dex.jobs()[0].argv.contains(&format!("--oat-location={want}")));
}

#[test]
fn a_second_dexopt_replaces_the_files_through_a_backup() {
    let v = dev("dexopt-replace");
    let apk = v.apk();
    let a = v.args(&apk);
    v.d.dexopt(&a).unwrap();
    let oat = apk.replace("base.apk", "oat/arm64/base.odex");
    std::fs::write(&oat, b"OLD").unwrap();
    v.d.dexopt(&a).unwrap();
    assert_eq!(std::fs::read(&oat).unwrap(), b"ODEX");
    assert!(!std::path::Path::new(&format!("{oat}.backup")).exists());
    assert!(!std::path::Path::new(&format!("{oat}.tmp")).exists());
}

#[test]
fn a_failed_dex2oat_keeps_the_old_artifacts_and_reports_the_wait_status() {
    let v = dev_with("dexopt-fail", Arc::new(FakeSpawner::with(|_| exited(1))), Arc::new(FakeSpawner::ok()));
    let apk = v.apk();
    let a = v.args(&apk);
    // pre-existing good artifacts
    let dir = apk.replace("base.apk", "oat/arm64");
    v.d.create_oat_dirs_for_test(&apk);
    std::fs::write(format!("{dir}/base.odex"), b"GOOD").unwrap();
    let e = v.d.dexopt(&a).unwrap_err();
    assert_eq!(
        e,
        rbbinder::Status::ServiceSpecific { code: 0x100, message: format!("Dex2oat invocation for {apk} failed with 0x0100") }
    );
    assert_eq!(std::fs::read(format!("{dir}/base.odex")).unwrap(), b"GOOD");
    assert!(!std::path::Path::new(&format!("{dir}/base.odex.tmp")).exists());
    assert!(!std::path::Path::new(&format!("{dir}/base.vdex.tmp")).exists());
    assert!(!std::path::Path::new(&format!("{dir}/base.vdex")).exists());
}

#[test]
fn an_installd_exit_code_is_named_in_the_error() {
    let v = dev_with("dexopt-flock", Arc::new(FakeSpawner::with(|_| exited(codes::FLOCK))), Arc::new(FakeSpawner::ok()));
    let apk = v.apk();
    let e = v.d.dexopt(&v.args(&apk)).unwrap_err();
    assert!(e.to_string().contains("failed: flock"), "{e}");
}

#[test]
fn a_failed_profile_guided_dexopt_clears_the_reference_profile_a_good_one_keeps_it() {
    let v = dev_with("dexopt-profile", Arc::new(FakeSpawner::with(|_| exited(1))), Arc::new(FakeSpawner::ok()));
    let apk = v.apk();
    let ref_dir = v.p(&format!("misc/profiles/ref/{PKG}"));
    std::fs::create_dir_all(&ref_dir).unwrap();
    std::fs::write(format!("{ref_dir}/primary.prof"), b"PROFILE-DATA").unwrap();
    let mut a = v.args(&apk);
    a.dex_flags |= DEXOPT_PROFILE_GUIDED;
    a.profile_name = Some("primary.prof".into());
    a.compiler_filter = "speed-profile".into();
    assert!(v.d.dexopt(&a).is_err());
    assert_eq!(std::fs::read(format!("{ref_dir}/primary.prof")).unwrap().len(), 0, "cleared on failure");
    // the profile was passed read-only to dex2oat
    assert!(v.dex.jobs()[0].argv.iter().any(|x| x.starts_with("--profile-file-fd=")));

    // with a working dex2oat the profile survives, and (with the format set) an app image is made
    let v = dev("dexopt-profile2");
    let apk = v.apk();
    let ref_dir = v.p(&format!("misc/profiles/ref/{PKG}"));
    std::fs::create_dir_all(&ref_dir).unwrap();
    std::fs::write(format!("{ref_dir}/primary.prof"), b"PROFILE-DATA").unwrap();
    v.props.set("dalvik.vm.appimageformat", "lz4");
    let mut a = v.args(&apk);
    a.dex_flags |= DEXOPT_PROFILE_GUIDED | DEXOPT_GENERATE_APP_IMAGE;
    a.profile_name = Some("primary.prof".into());
    v.d.dexopt(&a).unwrap();
    assert_eq!(std::fs::read(format!("{ref_dir}/primary.prof")).unwrap(), b"PROFILE-DATA");
    let art = apk.replace("base.apk", "oat/arm64/base.art");
    assert_eq!(std::fs::read(&art).unwrap(), b"ART");
    assert_eq!(v.meta(&art), (0o640, 1000, UID));
    assert!(v.dex.jobs()[0].argv.contains(&"--image-format=lz4".to_string()));
}

#[test]
fn no_app_image_for_an_empty_or_missing_reference_profile() {
    let v = dev("dexopt-noimage");
    let apk = v.apk();
    v.props.set("dalvik.vm.appimageformat", "lz4");
    let mut a = v.args(&apk);
    a.dex_flags |= DEXOPT_PROFILE_GUIDED | DEXOPT_GENERATE_APP_IMAGE;
    a.profile_name = Some("primary.prof".into());
    // the reference profile does not exist (and read-only opens do not create it)
    v.d.dexopt(&a).unwrap();
    assert!(!v.dex.jobs()[0].argv.iter().any(|x| x.starts_with("--app-image-fd")));
    assert!(!std::path::Path::new(&apk.replace("base.apk", "oat/arm64/base.art")).exists());
}

#[test]
fn the_vdex_input_depends_on_dexopt_needed() {
    let v = dev("dexopt-vdex");
    let apk = v.apk();
    let dir = apk.replace("base.apk", "oat/arm64");
    v.d.create_oat_dirs_for_test(&apk);
    std::fs::write(format!("{dir}/base.vdex"), b"OLDV").unwrap();
    // DEX2OAT_FOR_FILTER (3): the existing vdex of the output location is the input
    let mut a = v.args(&apk);
    a.dexopt_needed = DEX2OAT_FOR_FILTER;
    v.d.dexopt(&a).unwrap();
    let j = &v.dex.jobs()[0];
    let input = flag_fd(&j.argv, "--input-vdex-fd=").unwrap();
    assert!(input >= 0 && input != flag_fd(&j.argv, "--output-vdex-fd=").unwrap());
    // FOR_BOOT_IMAGE without profile: updated in place: input fd == output fd, compact dex off
    let mut a = v.args(&apk);
    a.dexopt_needed = DEX2OAT_FOR_BOOT_IMAGE;
    a.dex_flags |= DEXOPT_GENERATE_COMPACT_DEX;
    std::fs::write(format!("{dir}/base.vdex"), b"OLDV").unwrap();
    v.d.dexopt(&a).unwrap();
    let j = &v.dex.jobs()[1];
    assert_eq!(flag_fd(&j.argv, "--input-vdex-fd="), flag_fd(&j.argv, "--output-vdex-fd="));
    assert!(j.argv.contains(&"--compact-dex-level=none".to_string()));
    // a missing vdex with an odex-location action (negative): -1
    std::fs::remove_file(format!("{dir}/base.vdex")).unwrap();
    let mut a = v.args(&apk);
    a.dexopt_needed = -DEX2OAT_FOR_FILTER;
    v.d.dexopt(&a).unwrap();
    assert!(v.dex.jobs()[2].argv.contains(&"--input-vdex-fd=-1".to_string()));
}

#[test]
fn dex_metadata_and_class_loader_context_are_passed_down() {
    let v = dev("dexopt-dm");
    let apk = v.apk();
    let dm = apk.replace("base.apk", "base.dm");
    std::fs::write(&dm, build_stored_zip(&[("primary.prof", b"p")])).unwrap();
    let lib = apk.replace("base.apk", "lib.jar");
    std::fs::write(&lib, b"x").unwrap();
    let mut a = v.args(&apk);
    a.dex_metadata_path = Some(dm);
    a.class_loader_context = Some("PCL[]".into());
    v.d.dexopt(&a).unwrap();
    let j = &v.dex.jobs()[0];
    assert!(j.argv.iter().any(|x| x.starts_with("--dm-fd=")));
    assert!(j.argv.contains(&"--class-loader-context=PCL[]".to_string()));
    assert!(!j.argv.iter().any(|x| x.starts_with("--class-loader-context-fds")), "primary: no fds");
}

#[test]
fn bad_dexopt_arguments_are_rejected_before_anything_runs() {
    let v = dev("dexopt-bad");
    let apk = v.apk();
    let mut a = v.args(&apk);
    a.dex_flags = 1 << 20;
    assert_eq!(v.d.dexopt(&a).unwrap_err().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
    let mut a = v.args(&apk);
    a.dex_flags |= DEXOPT_STORAGE_CE;
    assert_eq!(v.d.dexopt(&a).unwrap_err().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
    let mut a = v.args(&apk);
    a.apk_path = "relative.apk".into();
    assert_eq!(v.d.dexopt(&a).unwrap_err().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
    let mut a = v.args(&apk);
    a.package_name = "no good".into();
    assert_eq!(v.d.dexopt(&a).unwrap_err().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
    let mut a = v.args(&apk);
    a.output_path = Some("/x/../y".into());
    assert_eq!(v.d.dexopt(&a).unwrap_err().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
    // a missing input file
    let mut a = v.args(&apk);
    a.apk_path = v.p(&format!("app/~~rnd/{PKG}-1/gone.apk"));
    let e = v.d.dexopt(&a).unwrap_err();
    assert!(e.to_string().contains("cannot open"), "{e}");
    assert!(v.dex.jobs().is_empty());
}

#[test]
fn an_unusable_oat_dir_falls_back_to_the_dalvik_cache() {
    let v = dev("dexopt-fallback");
    let apk = v.apk();
    let mut a = v.args(&apk);
    a.output_path = Some(v.p("not-an-app-dir/oat")); // createOatDirs refuses it
    assert_eq!(v.d.dexopt(&a), Ok(true));
    let want = Layout::new(&v.root).create_cache_path(&apk, "arm64").unwrap();
    assert!(std::path::Path::new(&want).exists());
}

#[test]
fn control_dexopt_blocking_cancels_running_dexopts_and_rejects_new_ones() {
    let holder: Arc<OnceLock<Arc<Installd>>> = Arc::new(OnceLock::new());
    let h2 = holder.clone();
    let dex = Arc::new(FakeSpawner::with(move |_| {
        // while dex2oat "runs", the framework asks to stop dexopt (and so kills the child)
        h2.get().unwrap().control_dexopt_blocking(true);
        signaled(libc::SIGKILL)
    }));
    let v = dev_with("dexopt-cancel", dex.clone(), Arc::new(FakeSpawner::ok()));
    holder.set(v.d.clone()).ok();
    let apk = v.apk();
    let ref_dir = v.p(&format!("misc/profiles/ref/{PKG}"));
    std::fs::create_dir_all(&ref_dir).unwrap();
    std::fs::write(format!("{ref_dir}/primary.prof"), b"PROFILE-DATA").unwrap();
    let mut a = v.args(&apk);
    a.dex_flags |= DEXOPT_PROFILE_GUIDED;
    a.profile_name = Some("primary.prof".into());
    // cancelled: not an error, completed = false, the reference profile is kept, no files remain
    assert_eq!(v.d.dexopt(&a), Ok(false));
    assert_eq!(dex.killed().len(), 1, "the child was killed");
    assert_eq!(std::fs::read(format!("{ref_dir}/primary.prof")).unwrap(), b"PROFILE-DATA");
    assert!(!std::path::Path::new(&apk.replace("base.apk", "oat/arm64/base.odex.tmp")).exists());
    assert!(v.d.is_dexopt_blocked());
    // blocked: new ones return at once
    let before = dex.jobs().len();
    assert_eq!(v.d.dexopt(&a), Ok(false));
    assert_eq!(dex.jobs().len(), before);
    // unblocked: back to normal (the handler would block again, so use a fresh runner state)
    v.d.control_dexopt_blocking(false);
    assert!(!v.d.is_dexopt_blocked());
}

// ---- secondary dex files -----------------------------------------------------------------------

fn secondary_dev(name: &str, analyzer_exit: i32) -> (Dev, String) {
    let calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(vec![]));
    let c2 = calls.clone();
    let dex = Arc::new(FakeSpawner::with(move |j| {
        c2.lock().unwrap().push(j.argv[0].clone());
        if j.argv[0].ends_with("dexoptanalyzer") {
            return exited(analyzer_exit);
        }
        fake_dex2oat(j)
    }));
    let v = dev_with(name, dex, Arc::new(FakeSpawner::ok()));
    let dir = v.p(&format!("user/0/{PKG}/files"));
    std::fs::create_dir_all(&dir).unwrap();
    // the app's own dirs
    let ce = v.p(&format!("user/0/{PKG}"));
    for d in [&ce, &dir] {
        std::os::unix::fs::chown(d, Some(UID), Some(UID)).unwrap();
    }
    let dex_path = format!("{dir}/plugin.jar");
    std::fs::write(&dex_path, b"PK").unwrap();
    std::os::unix::fs::chown(&dex_path, Some(UID), Some(UID)).unwrap();
    (v, dex_path)
}

fn secondary_args(v: &Dev, dex_path: &str) -> DexoptArgs {
    let mut a = v.args(dex_path);
    a.output_path = None;
    a.dex_flags = DEXOPT_SECONDARY_DEX | DEXOPT_STORAGE_CE | DEXOPT_BOOTCOMPLETE;
    a
}

#[test]
fn a_secondary_dex_is_analysed_then_compiled_into_its_oat_dir_owned_by_the_app() {
    let (v, dex) = secondary_dev("sec1", 1); // dexoptanalyzer: dex2oat_from_scratch
    assert_eq!(v.d.dexopt(&secondary_args(&v, &dex)), Ok(true));
    let oat = dex.replace("files/plugin.jar", "files/oat/arm64/plugin.odex");
    assert_eq!(std::fs::read(&oat).unwrap(), b"ODEX");
    // secondary artifacts are owned by the app (the code is its own)
    assert_eq!(v.meta(&oat), (0o640, UID, UID));
    assert_eq!(v.meta(&dex.replace("plugin.jar", "oat")), (0o771, UID, UID));
    assert_eq!(v.meta(&dex.replace("plugin.jar", "oat/arm64")), (0o771, UID, UID));
    // two jobs ran: the analyzer first, then dex2oat
    let jobs = v.dex.jobs();
    assert_eq!(jobs.len(), 2);
    let an = &jobs[0];
    assert!(an.argv[0].ends_with("/dexoptanalyzer"));
    assert!(an.argv.contains(&format!("--dex-file={dex}")));
    assert!(an.argv.contains(&"--profile-analysis-result=3".to_string()), "no profiles: DONT_OPTIMIZE_EMPTY_PROFILES");
    assert!(an.argv.contains(&"--compiler-filter=speed".to_string()));
    assert_eq!(an.exec_fail_code, 204);
    assert!(jobs[1].argv[0].ends_with("/dex2oat32"));
    // both as the app
    assert_eq!(v.dex.requests().iter().map(|r| r.0).collect::<Vec<_>>(), vec![Some(UID), Some(UID)]);
}

#[test]
fn a_secondary_dex_that_needs_nothing_is_not_compiled() {
    let (v, dex) = secondary_dev("sec0", 0);
    assert_eq!(v.d.dexopt(&secondary_args(&v, &dex)), Ok(true));
    assert_eq!(v.dex.jobs().len(), 1, "only the analyzer");
    assert!(!std::path::Path::new(&dex.replace("files/plugin.jar", "files/oat/arm64/plugin.odex")).exists());
    // DEXOPT_FORCE compiles anyway
    let mut a = secondary_args(&v, &dex);
    a.dex_flags |= DEXOPT_FORCE;
    v.d.dexopt(&a).unwrap();
    assert_eq!(v.dex.jobs().len(), 3);
}

#[test]
fn a_secondary_dex_that_is_gone_needs_nothing_and_analyzer_failures_are_errors() {
    let (v, dex) = secondary_dev("sec205", 205);
    assert_eq!(v.d.dexopt(&secondary_args(&v, &dex)), Ok(true));
    assert_eq!(v.dex.jobs().len(), 1);
    // path validation failure of the child
    let (v, _dex) = secondary_dev("sec200", 1);
    let other = v.p("user/0/some.other.app/files/x.jar");
    let mut a = secondary_args(&v, &other);
    a.apk_path = other;
    let e = v.d.dexopt(&a).unwrap_err();
    assert_eq!(e, rbbinder::Status::ServiceSpecific { code: -1, message: "Dexoptanalyzer path validation failed".into() });
    // the storage flag is mandatory and exclusive
    let (v, dex) = secondary_dev("secflags", 1);
    let mut a = secondary_args(&v, &dex);
    a.dex_flags = DEXOPT_SECONDARY_DEX;
    assert!(v.d.dexopt(&a).unwrap_err().to_string().contains("storage flag must be set"));
    a.dex_flags = DEXOPT_SECONDARY_DEX | DEXOPT_STORAGE_CE | DEXOPT_STORAGE_DE;
    assert!(v.d.dexopt(&a).unwrap_err().to_string().contains("Ambiguous"));
    // an analyzer that says "oat file" (2/3) is an error: we only deal with odex
    let (v, dex) = secondary_dev("sec2", 2);
    assert!(v.d.dexopt(&secondary_args(&v, &dex)).unwrap_err().to_string().contains("status of an oat file"));
}

#[test]
fn a_secondary_dex_with_a_class_loader_context_flattens_it_first() {
    let calls: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(vec![]));
    let c2 = calls.clone();
    let dex = Arc::new(FakeSpawner::with(move |j| {
        c2.lock().unwrap().push(j.argv.clone());
        if j.argv.iter().any(|a| a == "--flatten-class-loader-context") {
            return exited(50); // kFlattenClassLoaderContextSuccess (stdout is empty with the fake)
        }
        if j.argv[0].ends_with("dexoptanalyzer") {
            return exited(1);
        }
        fake_dex2oat(j)
    }));
    let v = dev_with("secctx", dex, Arc::new(FakeSpawner::ok()));
    let dir = v.p(&format!("user/0/{PKG}/files"));
    std::fs::create_dir_all(&dir).unwrap();
    for d in [v.p(&format!("user/0/{PKG}")), dir.clone()] {
        std::os::unix::fs::chown(&d, Some(UID), Some(UID)).unwrap();
    }
    let dex_path = format!("{dir}/plugin.jar");
    std::fs::write(&dex_path, b"PK").unwrap();
    let mut a = secondary_args(&v, &dex_path);
    a.class_loader_context = Some("PCL[]".into());
    assert_eq!(v.d.dexopt(&a), Ok(true));
    let calls = calls.lock().unwrap();
    assert_eq!(calls[0][1], "--flatten-class-loader-context");
    assert_eq!(calls[0][2], "--class-loader-context=PCL[]");
    assert!(calls[1].contains(&"--class-loader-context=PCL[]".to_string()), "analyzer");
    assert!(calls[2].contains(&"--class-loader-context=PCL[]".to_string()), "dex2oat");
}

// ---- profiles ----------------------------------------------------------------------------------

fn prof_dev(name: &str, profman_exit: i32) -> Dev {
    let prof = Arc::new(FakeSpawner::with(move |_| exited(profman_exit)));
    let v = dev_with(name, Arc::new(FakeSpawner::ok()), prof);
    // an installed app with a current and a reference profile
    for d in [format!("misc/profiles/cur/0/{PKG}"), format!("misc/profiles/ref/{PKG}")] {
        std::fs::create_dir_all(v.p(&d)).unwrap();
    }
    std::fs::write(v.p(&format!("misc/profiles/cur/0/{PKG}/primary.prof")), b"CURRENT").unwrap();
    std::fs::write(v.p(&format!("misc/profiles/ref/{PKG}/primary.prof")), b"REFERENCE").unwrap();
    v
}

fn read(v: &Dev, rel: &str) -> Vec<u8> {
    std::fs::read(v.p(rel)).unwrap()
}

#[test]
fn merge_profiles_maps_profman_exit_codes_and_clears_what_profman_says() {
    let cur = format!("misc/profiles/cur/0/{PKG}/primary.prof");
    let rf = format!("misc/profiles/ref/{PKG}/primary.prof");
    // 1: compile; the current profiles were merged into the reference one and are cleared
    let v = prof_dev("merge1", PROFMAN_COMPILE_FOR_TEST);
    assert_eq!(v.d.merge_profiles(UID as i32, PKG, "primary.prof"), Ok(PROFILES_ANALYSIS_OPTIMIZE));
    assert_eq!(read(&v, &cur).len(), 0);
    assert_eq!(read(&v, &rf), b"REFERENCE");
    let j = &v.prof.jobs()[0];
    assert_eq!(j.argv[0], "/apex/com.android.art/bin/profman");
    assert_eq!(j.argv[1], flag_arg("--reference-profile-file-fd=", &j.argv));
    assert!(j.argv.iter().any(|a| a.starts_with("--profile-file-fd=")));
    assert_eq!(j.exec_fail_code, codes::PROFMAN_EXEC);
    assert_eq!(v.prof.requests(), vec![(Some(UID), false)]);
    // 2: small delta: nothing cleared
    let v = prof_dev("merge2", 2);
    assert_eq!(v.d.merge_profiles(UID as i32, PKG, "primary.prof"), Ok(PROFILES_ANALYSIS_DONT_OPTIMIZE_SMALL_DELTA));
    assert_eq!(read(&v, &cur), b"CURRENT");
    // 7: empty profiles
    let v = prof_dev("merge7", 7);
    assert_eq!(v.d.merge_profiles(UID as i32, PKG, "primary.prof"), Ok(PROFILES_ANALYSIS_DONT_OPTIMIZE_EMPTY_PROFILES));
    // 3 (bad profiles) and 6 (versions) and unknown: both cleared
    for code in [3, 6, 99] {
        let v = prof_dev(&format!("merge{code}"), code);
        assert_eq!(v.d.merge_profiles(UID as i32, PKG, "primary.prof"), Ok(PROFILES_ANALYSIS_DONT_OPTIMIZE_SMALL_DELTA), "{code}");
        assert_eq!(read(&v, &cur).len(), 0, "{code}");
        assert_eq!(read(&v, &rf).len(), 0, "{code}");
    }
    // 4 / 5: IO / locking errors are temporary: nothing cleared
    for code in [4, 5] {
        let v = prof_dev(&format!("merge{code}"), code);
        assert_eq!(v.d.merge_profiles(UID as i32, PKG, "primary.prof"), Ok(PROFILES_ANALYSIS_DONT_OPTIMIZE_SMALL_DELTA));
        assert_eq!(read(&v, &cur), b"CURRENT");
        assert_eq!(read(&v, &rf), b"REFERENCE");
    }
    // profman killed by a signal: the reference profile (the output) may be corrupt: removed
    let v = dev_with("mergesig", Arc::new(FakeSpawner::ok()), Arc::new(FakeSpawner::with(|_| signaled(11))));
    for d in [format!("misc/profiles/cur/0/{PKG}"), format!("misc/profiles/ref/{PKG}")] {
        std::fs::create_dir_all(v.p(&d)).unwrap();
    }
    std::fs::write(v.p(&cur), b"CURRENT").unwrap();
    std::fs::write(v.p(&rf), b"REFERENCE").unwrap();
    assert_eq!(v.d.merge_profiles(UID as i32, PKG, "primary.prof"), Ok(PROFILES_ANALYSIS_DONT_OPTIMIZE_SMALL_DELTA));
    assert!(!std::path::Path::new(&v.p(&rf)).exists());
}

const PROFMAN_COMPILE_FOR_TEST: i32 = 1;

fn flag_arg(prefix: &str, argv: &[String]) -> String {
    argv.iter().find(|a| a.starts_with(prefix)).cloned().unwrap()
}

#[test]
fn merge_profiles_without_profiles_does_not_even_run_profman() {
    let v = prof_dev("merge-empty", 0);
    std::fs::remove_file(v.p(&format!("misc/profiles/cur/0/{PKG}/primary.prof"))).unwrap();
    assert_eq!(v.d.merge_profiles(UID as i32, PKG, "primary.prof"), Ok(PROFILES_ANALYSIS_DONT_OPTIMIZE_EMPTY_PROFILES));
    assert!(v.prof.jobs().is_empty());
    // the reference profile was created (read-write open), owned by the app, mode 0640
    assert_eq!(v.meta(&v.p(&format!("misc/profiles/ref/{PKG}/primary.prof"))), (0o640, UID, UID));
}

#[test]
fn clear_destroy_and_delete_profiles() {
    let v = prof_dev("clear", 0);
    let cur = format!("misc/profiles/cur/0/{PKG}/primary.prof");
    let rf = format!("misc/profiles/ref/{PKG}/primary.prof");
    v.d.clear_app_profiles(PKG, "primary.prof").unwrap();
    assert_eq!(read(&v, &cur).len(), 0);
    assert_eq!(read(&v, &rf).len(), 0);
    assert_eq!(v.d.clear_app_profiles(PKG, "primary").unwrap_err().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
    assert_eq!(v.d.clear_app_profiles(PKG, "a/b.prof").unwrap_err().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
    v.d.delete_reference_profile(PKG, "primary.prof").unwrap();
    assert!(!std::path::Path::new(&v.p(&rf)).exists());
    v.d.delete_reference_profile(PKG, "primary.prof").unwrap(); // already gone
    assert_eq!(v.d.delete_reference_profile(PKG, "../x").unwrap_err().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
    v.d.destroy_app_profiles(PKG).unwrap();
    assert!(!std::path::Path::new(&v.p(&format!("misc/profiles/cur/0/{PKG}"))).exists());
    assert!(!std::path::Path::new(&v.p(&format!("misc/profiles/ref/{PKG}"))).exists());
}

#[test]
fn dump_profiles_runs_profman_into_the_profman_dir() {
    let prof = Arc::new(FakeSpawner::with(|j| {
        write_fd(flag_fd(&j.argv, "--dump-output-to-fd=").unwrap(), b"HRM-DUMP");
        exited(0)
    }));
    let v = dev_with("dump", Arc::new(FakeSpawner::ok()), prof.clone());
    std::fs::create_dir_all(v.p(&format!("misc/profiles/cur/0/{PKG}"))).unwrap();
    std::fs::write(v.p(&format!("misc/profiles/cur/0/{PKG}/primary.prof")), b"CURRENT").unwrap();
    let apk = v.apk();
    assert_eq!(v.d.dump_profiles(UID as i32, PKG, "primary.prof", &apk, true), Ok(true));
    let out = v.p(&format!("misc/profman/{PKG}-primary.prof.txt"));
    assert_eq!(std::fs::read(&out).unwrap(), b"HRM-DUMP");
    assert_eq!(v.meta(&out).0, 0o644);
    let argv = &prof.jobs()[0].argv;
    assert_eq!(argv[1], "--dump-classes-and-methods");
    assert!(argv.contains(&"--dex-location=base.apk".to_string()));
    assert!(argv.iter().any(|a| a.starts_with("--apk-fd=")));
}

#[test]
fn copy_system_profile_writes_the_reference_profile_as_the_app() {
    let v = prof_dev("copysys", 0);
    let sys = v.p("system-profile/primary.prof");
    std::fs::create_dir_all(v.p("system-profile")).unwrap();
    std::fs::write(&sys, b"SYSTEM-PROFILE").unwrap();
    assert_eq!(v.d.copy_system_profile(&sys, UID as i32, PKG, "primary.prof"), Ok(true));
    assert_eq!(read(&v, &format!("misc/profiles/ref/{PKG}/primary.prof")), b"SYSTEM-PROFILE");
    assert_eq!(v.meta(&v.p(&format!("misc/profiles/ref/{PKG}/primary.prof"))), (0o640, UID, UID));
    // done by a child as the app
    assert_eq!(v.prof.requests(), vec![(Some(UID), false)]);
    // a profile that is not there
    assert_eq!(v.d.copy_system_profile(&v.p("nope.prof"), UID as i32, PKG, "primary.prof"), Ok(false));
    // names must end in .prof
    assert_eq!(v.d.copy_system_profile(&v.p("x"), UID as i32, PKG, "primary.prof").unwrap_err().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
    // the app holds the lock (it is running): not written
    let lock = rbinstalld::rfile::open_raw(&v.p(&format!("misc/profiles/ref/{PKG}/primary.prof")), libc::O_RDWR, 0).unwrap();
    use std::os::fd::AsRawFd;
    rbinstalld::rfile::flock(lock.as_raw_fd(), libc::LOCK_EX).unwrap();
    std::fs::write(&sys, b"OTHER").unwrap();
    assert_eq!(v.d.copy_system_profile(&sys, UID as i32, PKG, "primary.prof"), Ok(false));
    assert_eq!(read(&v, &format!("misc/profiles/ref/{PKG}/primary.prof")), b"SYSTEM-PROFILE");
}

#[test]
fn prepare_app_profile_creates_the_current_profile_and_installs_the_dex_metadata_profile() {
    let v = prof_dev("prepare", 0);
    std::fs::remove_file(v.p(&format!("misc/profiles/cur/0/{PKG}/primary.prof"))).unwrap();
    let apk = v.apk();
    let dm = v.p("base.dm");
    std::fs::write(&dm, build_stored_zip(&[("primary.prof", b"DMPROF"), ("primary.prm", b"")])).unwrap();
    assert_eq!(v.d.prepare_app_profile(PKG, 0, UID as i32, "primary.prof", &apk, Some(&dm)), Ok(true));
    assert_eq!(v.meta(&v.p(&format!("misc/profiles/cur/0/{PKG}/primary.prof"))), (0o600, UID, UID));
    let argv = &v.prof.jobs()[0].argv;
    assert!(argv.contains(&"--copy-and-update-profile-key".to_string()));
    assert!(argv.contains(&format!("--dex-location={apk}")));
    // run with the app's shared gid as identity (drop_capabilities(app_shared_gid))
    assert_eq!(v.prof.requests(), vec![(Some(50123), false)]);
    // no profile in the dm: profman does not run
    let v2 = prof_dev("prepare2", 0);
    std::fs::remove_file(v2.p(&format!("misc/profiles/cur/0/{PKG}/primary.prof"))).unwrap();
    std::fs::write(&dm, build_stored_zip(&[("primary.prm", b"")])).unwrap();
    assert_eq!(v2.d.prepare_app_profile(PKG, 0, UID as i32, "primary.prof", &apk, Some(&dm)), Ok(true));
    assert!(v2.prof.jobs().is_empty());
    // USER_NULL: only the reference profile is prepared
    std::fs::write(&dm, build_stored_zip(&[("primary.prof", b"X")])).unwrap();
    assert_eq!(v2.d.prepare_app_profile(PKG, USER_NULL_FOR_TEST, UID as i32, "primary.prof", &apk, Some(&dm)), Ok(true));
    assert_eq!(v2.prof.jobs().len(), 1);
    // an invalid user
    assert!(v2.d.prepare_app_profile(PKG, -7, UID as i32, "primary.prof", &apk, None).is_err());
}

const USER_NULL_FOR_TEST: i32 = -10000;

#[test]
fn profile_snapshots_of_an_app() {
    let v = prof_dev("snap", 0);
    let apk = v.apk();
    assert_eq!(v.d.create_profile_snapshot(10123, PKG, "primary.prof", &apk), Ok(true));
    let snap = v.p(&format!("misc/profiles/ref/{PKG}/primary.prof.snapshot"));
    assert_eq!(v.meta(&snap), (0o600, 1000, 1000));
    let argv = &v.prof.jobs()[0].argv;
    assert!(argv.contains(&"--force-merge".to_string()));
    assert!(!argv.contains(&"--boot-image-merge".to_string()));
    assert_eq!(v.prof.requests(), vec![(Some(50123), false)]);
    v.d.destroy_profile_snapshot(PKG, "primary.prof").unwrap();
    assert!(!std::path::Path::new(&snap).exists());
    v.d.destroy_profile_snapshot(PKG, "primary.prof").unwrap();
    // profman failing: false
    let v = prof_dev("snap2", 3);
    let apk = v.apk();
    assert_eq!(v.d.create_profile_snapshot(10123, PKG, "primary.prof", &apk), Ok(false));
}

#[test]
fn boot_image_profile_snapshot_aggregates_every_apps_profiles_in_batches() {
    let v = prof_dev("bootsnap", 0);
    for i in 0..25 {
        let d = v.p(&format!("misc/profiles/cur/0/com.app{i}.x"));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(format!("{d}/primary.prof"), b"P").unwrap();
    }
    let apk = v.apk();
    assert_eq!(v.d.create_profile_snapshot(-1, "android", "android.prof", &apk), Ok(true));
    // 25 app profiles + the test app's two = 27 non empty profiles: batches of 10
    let jobs = v.prof.jobs();
    assert_eq!(jobs.len(), 3);
    for j in &jobs {
        assert!(j.argv.contains(&"--boot-image-merge".to_string()));
        assert!(j.argv.contains(&"--force-merge".to_string()));
    }
    assert_eq!(v.prof.requests()[0], (Some(1000), false));
    // the package's ref dir was prepared (system:system, 0770)
    assert_eq!(v.meta(&v.p("misc/profiles/ref/android")), (0o770, 1000, 1000));
    // an empty class path
    assert_eq!(v.d.create_profile_snapshot(-1, "android", "android.prof", ""), Ok(false));
}

// ---- reconcile / hash of secondary dex (in-memory fs) ------------------------------------------

fn memdev() -> (Arc<MemFs>, Installd, Arc<FakeSpawner>) {
    let fs = Arc::new(MemFs::new());
    let dex = Arc::new(FakeSpawner::ok());
    let d = Installd::new(Layout::new("/data"), fs.clone(), Arc::new(MapProps::new()), dex.clone(), Arc::new(FakeSpawner::ok()));
    (fs, d, dex)
}

#[test]
fn reconcile_reports_existence_and_cleans_up_artifacts_of_a_vanished_dex() {
    let (fs, d, dex) = memdev();
    let dir = format!("/data/user/0/{PKG}/files");
    let x = format!("{dir}/x.jar");
    fs.mkdir_p(&dir, 0o700, UID, UID);
    fs.put_file(&x, b"PK", 0o600, UID, UID, 1);
    let isas = vec!["arm64".to_string()];
    assert_eq!(d.reconcile_secondary_dex_file(&x, PKG, UID as i32, &isas, None, FLAG_STORAGE_CE), Ok(true));
    assert_eq!(dex.requests(), vec![(Some(UID), false)], "as the app");
    // the dex disappears: its odex/vdex/art, profiles and the empty oat dirs go
    for f in ["x.odex", "x.vdex", "x.art"] {
        fs.put_file(&format!("{dir}/oat/arm64/{f}"), b"x", 0o600, UID, UID, 1);
    }
    fs.put_file(&format!("{dir}/oat/x.jar.cur.prof"), b"x", 0o600, UID, UID, 1);
    fs.put_file(&format!("{dir}/oat/x.jar.prof"), b"x", 0o600, UID, UID, 1);
    fs.put_file(&format!("{x}.prof"), b"x", 0o600, UID, UID, 1);
    fs.unlink(&x).unwrap();
    assert_eq!(d.reconcile_secondary_dex_file(&x, PKG, UID as i32, &isas, None, FLAG_STORAGE_CE), Ok(false));
    assert!(fs.list(&dir).is_empty(), "{:?}", fs.all_paths());
    // an invalid path (not under the app's data): treated as not existing
    assert_eq!(d.reconcile_secondary_dex_file("/data/user/0/other.pkg/x.jar", PKG, UID as i32, &isas, None, FLAG_STORAGE_CE), Ok(false));
    // bad flag / no isas
    assert!(d.reconcile_secondary_dex_file(&x, PKG, UID as i32, &isas, None, 0).is_err());
    assert!(d.reconcile_secondary_dex_file(&x, PKG, UID as i32, &[], None, FLAG_STORAGE_CE).is_err());
    // DE storage is a different directory
    assert_eq!(
        d.reconcile_secondary_dex_file(&format!("/data/user_de/0/{PKG}/y.jar"), PKG, UID as i32, &isas, None, FLAG_STORAGE_DE),
        Ok(false)
    );
}

#[test]
fn hash_secondary_dex_file_is_sha256_computed_as_the_app() {
    let (fs, d, dex) = memdev();
    let x = format!("/data/user/0/{PKG}/files/x.jar");
    fs.mkdir_p(&format!("/data/user/0/{PKG}/files"), 0o700, UID, UID);
    fs.put_file(&x, b"abc", 0o600, UID, UID, 1);
    let h = d.hash_secondary_dex_file(&x, PKG, UID as i32, None, FLAG_STORAGE_CE).unwrap();
    let hex: String = h.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(hex, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    assert_eq!(dex.requests(), vec![(Some(UID), false)]);
    // a missing file hashes to nothing (not an error)
    assert_eq!(d.hash_secondary_dex_file(&format!("{x}.gone"), PKG, UID as i32, None, FLAG_STORAGE_CE), Ok(vec![]));
    // a symlink is refused (O_NOFOLLOW); paths outside the app dir too
    fs.put_symlink(&format!("/data/user/0/{PKG}/files/l.jar"), "/etc/passwd");
    assert!(d.hash_secondary_dex_file(&format!("/data/user/0/{PKG}/files/l.jar"), PKG, UID as i32, None, FLAG_STORAGE_CE).is_err());
    assert!(d.hash_secondary_dex_file("/etc/passwd", PKG, UID as i32, None, FLAG_STORAGE_CE).is_err());
    assert!(d.hash_secondary_dex_file(&x, PKG, UID as i32, None, 0).is_err());
}

// A tiny hook the tests above use to pre-create oat dirs the way installd does.
trait OatHelper {
    fn create_oat_dirs_for_test(&self, apk: &str);
}
impl OatHelper for Installd {
    fn create_oat_dirs_for_test(&self, apk: &str) {
        let dir = apk.rsplit_once('/').unwrap().0;
        self.create_oat_dirs(PKG, &format!("{dir}/oat"), &["arm64".to_string()]).unwrap();
    }
}

#[allow(dead_code)]
fn _props(_: &dyn Properties) {}
