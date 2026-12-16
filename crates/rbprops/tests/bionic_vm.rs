//! Validation against the REAL Android 16 bionic: `getprop`/`setprop` from the extracted rootfs
//! (android/rootfs) run in the VM rig, chrooted, against a property directory created by this
//! crate, and talking to this crate's property service socket.
//!
//! Needs the staged rootfs subset (run `crates/rbprops/tests/bionic/run.sh`, which stages it
//! and runs this test in the VM with `RBVM_ADD`). Under plain `cargo test` the test is ignored.

use std::ffi::CString;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rbprops::client;
use rbprops::service::{ContextsSource, CtlRequest, InitOptions, ServiceConfig};
use rbprops::{PropertyReader, PropertyService};

const STAGE: &str = "/stage";

fn mount(src: &str, target: &str, fstype: &str) {
    let (s, t, f) = (CString::new(src).unwrap(), CString::new(target).unwrap(), CString::new(fstype).unwrap());
    // SAFETY: valid NUL terminated strings; no data argument.
    let r = unsafe { libc::mount(s.as_ptr(), t.as_ptr(), f.as_ptr(), 0, std::ptr::null()) };
    assert_eq!(r, 0, "mount {fstype} on {target}: {}", std::io::Error::last_os_error());
}

/// Run a command from the staged rootfs: chroot into it, optionally drop to `uid`.
fn run(uid: Option<u32>, prog: &str, args: &[&str]) -> Output {
    let mut c = Command::new(prog);
    c.args(args).env_clear().env("ANDROID_ROOT", "/system").env("PATH", "/system/bin");
    // SAFETY: only async-signal-safe libc calls between fork and exec.
    unsafe {
        c.pre_exec(move || {
            let root = CString::new(STAGE).unwrap();
            if libc::chroot(root.as_ptr()) != 0 || libc::chdir(c"/".as_ptr()) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if let Some(u) = uid {
                if libc::setgid(u) != 0 || libc::setuid(u) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    c.output().unwrap_or_else(|e| panic!("run {prog}: {e}"))
}

fn text(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).trim_end_matches('\n').to_string()
}

fn getprop(name: &str) -> String {
    let o = run(None, "/system/bin/getprop", &[name]);
    assert!(o.status.success(), "getprop {name}: {}", String::from_utf8_lossy(&o.stderr));
    text(&o)
}

/// Parse the `[name]: [value]` lines of `getprop` (values may not contain newlines here).
fn parse_getprop(out: &str) -> Vec<(String, String)> {
    let mut v: Vec<_> = out
        .lines()
        .filter_map(|l| {
            let l = l.strip_prefix('[')?;
            let (n, rest) = l.split_once("]: [")?;
            Some((n.to_string(), rest.strip_suffix(']')?.to_string()))
        })
        .collect();
    v.sort();
    v
}

#[test]
#[ignore = "needs the staged Android rootfs in the VM: run crates/rbprops/tests/bionic/run.sh"]
fn real_bionic_getprop_setprop() {
    assert!(
        Path::new("/stage/system/bin/toolbox").exists(),
        "/stage is missing: run crates/rbprops/tests/bionic/run.sh (it stages android/rootfs and sets RBVM_ADD)"
    );
    // like init: /dev is a tmpfs, /dev/__properties__ and /dev/socket live on it
    mount("tmpfs", "/stage/dev", "tmpfs");
    mount("proc", "/stage/proc", "proc");

    let long_value: String = (0..400).map(|i| (b'A' + (i % 26) as u8) as char).collect();
    let uni = "héllo wörld ☃  two  spaces";
    let ctl_log = Arc::new(Mutex::new(Vec::<CtlRequest>::new()));
    let changes = Arc::new(AtomicUsize::new(0));

    let opts = InitOptions {
        config: ServiceConfig { persist_dir: Some("/stage/data/property".into()), ..Default::default() },
        contexts: ContextsSource::Auto, // the real plat_property_contexts of the image
        cmdline: Some("androidboot.hardware=ranchu androidboot.serialno=RBTEST1 androidboot.mode=normal".into()),
        bootconfig: Some(String::new()),
        overrides: vec![
            ("ro.rbtest.long".into(), long_value.clone()),
            ("ro.rbtest.unicode".into(), uni.into()),
            ("ro.rbtest.edge91".into(), "e".repeat(91)),
            ("ro.rbtest.edge92".into(), "f".repeat(92)),
            ("sys.rbtest.counter".into(), "0".into()),
            ("debug.rbtest.empty".into(), String::new()),
        ],
        ..Default::default()
    };
    let (svc, report) = PropertyService::from_dirs(Path::new(STAGE), Path::new("/stage/dev/__properties__"), &opts).unwrap();
    println!(
        "init: {} properties ({} ro, {} long), {} areas, files {:?}",
        report.properties, report.ro, report.long, report.areas, report.load.loaded
    );
    assert!(report.properties > 200 && report.areas > 100, "real image data was loaded");
    {
        let (c, ch) = (ctl_log.clone(), changes.clone());
        svc.set_ctl_handler(move |r| c.lock().unwrap().push(r.clone()));
        svc.on_property_change(move |_, _| {
            ch.fetch_add(1, Ordering::SeqCst);
        });
    }
    svc.load_persistent();
    let mut server = svc.serve(Path::new("/stage/dev/socket/property_service"), 0o666, None).unwrap();

    // 1. the real reader sees ordinary values
    assert_eq!(getprop("ro.build.version.sdk"), "36");
    assert_eq!(getprop("ro.build.version.sdk_full"), "36.1");
    assert_eq!(getprop("ro.boot.hardware"), "ranchu");
    assert_eq!(getprop("ro.hardware"), "ranchu");
    assert_eq!(getprop("ro.serialno"), "RBTEST1");
    assert_eq!(getprop("ro.bootmode"), "normal");
    assert_eq!(getprop("ro.property_service.version"), "2");
    assert_eq!(getprop("ro.product.cpu.abilist"), "x86_64,arm64-v8a");
    // 2. long ro value (>= 92 bytes), unicode with spaces, 91/92 byte edges, empty, default
    assert_eq!(getprop("ro.rbtest.long"), long_value);
    assert_eq!(getprop("ro.rbtest.unicode"), uni);
    assert_eq!(getprop("ro.rbtest.edge91"), "e".repeat(91));
    assert_eq!(getprop("ro.rbtest.edge92"), "f".repeat(92));
    assert_eq!(getprop("debug.rbtest.empty"), "");
    assert_eq!(getprop("does.not.exist"), "");
    let o = run(None, "/system/bin/getprop", &["does.not.exist", "dflt value"]);
    assert_eq!(text(&o), "dflt value");

    // 3. the full listing is exactly our store
    let o = run(None, "/system/bin/getprop", &[]);
    assert!(o.status.success());
    let real = parse_getprop(&text(&o));
    let mut ours: Vec<(String, String)> = svc.list().into_iter().map(|p| (p.name, p.value)).collect();
    ours.sort();
    assert_eq!(real.len(), ours.len(), "same number of properties");
    assert_eq!(real, ours, "bionic's getprop lists exactly what the library holds");

    // 4. setprop through the socket as root: add, update, ro refused, read back by bionic
    let o = run(None, "/system/bin/setprop", &["sys.rbtest.counter", "1"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(getprop("sys.rbtest.counter"), "1");
    assert_eq!(svc.get("sys.rbtest.counter").unwrap(), "1");
    let o = run(None, "/system/bin/setprop", &["sys.rbtest.new", "a value with spaces ☃"]);
    assert!(o.status.success());
    assert_eq!(getprop("sys.rbtest.new"), "a value with spaces ☃");
    let o = run(None, "/system/bin/setprop", &["ro.build.version.sdk", "1"]);
    assert!(!o.status.success(), "ro.* is write-once");
    assert_eq!(getprop("ro.build.version.sdk"), "36");
    let o = run(None, "/system/bin/setprop", &["sys.rbtest.toolong", &"x".repeat(100)]);
    assert!(!o.status.success(), "non-ro value >= 92 bytes is refused (client side)");
    assert_eq!(client::set_property(Path::new("/stage/dev/socket/property_service"), "sys.rbtest.toolong", &"x".repeat(100)).unwrap(), rbprops::code::PROP_ERROR_INVALID_VALUE);
    // a new long ro value through the socket, read back by bionic
    let o = run(None, "/system/bin/setprop", &["ro.rbtest.late_long", &long_value]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(getprop("ro.rbtest.late_long"), long_value);

    // 5. an app uid may read everything but set nothing
    let o = run(Some(10123), "/system/bin/getprop", &["ro.build.version.sdk"]);
    assert_eq!(text(&o), "36", "{}", String::from_utf8_lossy(&o.stderr));
    let o = run(Some(10123), "/system/bin/setprop", &["sys.rbtest.counter", "666"]);
    assert!(!o.status.success(), "apps are denied by the policy");
    assert_eq!(getprop("sys.rbtest.counter"), "1");
    // shell may set debug.*
    let o = run(Some(2000), "/system/bin/setprop", &["debug.rbtest.shell", "yes"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(getprop("debug.rbtest.shell"), "yes");

    // 6. persist.* goes to the store dir, ctl.* to the handler
    let o = run(None, "/system/bin/setprop", &["persist.rbtest.keep", "kept value"]);
    assert!(o.status.success());
    assert_eq!(std::fs::read_to_string("/stage/data/property/persist.rbtest.keep").unwrap(), "kept value");
    let o = run(None, "/system/bin/setprop", &["ctl.start", "rbtest_service"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let ctl = ctl_log.lock().unwrap().clone();
    assert_eq!(ctl.len(), 1, "{ctl:?}");
    assert_eq!((ctl[0].msg.as_str(), ctl[0].arg.as_str()), ("start", "rbtest_service"));
    assert!(changes.load(Ordering::SeqCst) >= 5);

    // 7. the dirty-bit protocol against the real reader: a writer updates a property between
    //    values of different lengths while real getprop processes read it; every value they print
    //    must be one that was written (no torn value).
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer = {
        let (svc, stop) = (svc.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut i = 0u32;
            while !stop.load(Ordering::Relaxed) {
                i += 1;
                let v = match i % 3 {
                    0 => "a".repeat(5),
                    1 => "b".repeat(60),
                    _ => "c".repeat(91),
                };
                svc.set("sys.rbtest.race", &v, rbprops::Cred::INIT).unwrap();
            }
            i
        })
    };
    svc.set("sys.rbtest.race", "init", rbprops::Cred::INIT).unwrap();
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..60 {
        let v = getprop("sys.rbtest.race");
        assert!(
            v == "init" || v == "a".repeat(5) || v == "b".repeat(60) || v == "c".repeat(91),
            "torn value seen by real bionic: {v:?}"
        );
        seen.insert(v.len());
    }
    stop.store(true, Ordering::Relaxed);
    let writes = writer.join().unwrap();
    println!("race: {writes} updates while bionic read; value lengths it saw: {seen:?}");
    assert!(seen.len() >= 2, "the writer was really changing the value while bionic read it");

    // 8. a fresh independent reader of the same directory agrees with bionic and the library
    let rd = PropertyReader::open(Path::new("/stage/dev/__properties__")).unwrap();
    assert_eq!(rd.get("ro.rbtest.long").unwrap(), long_value);
    assert_eq!(rd.get("sys.rbtest.new").unwrap(), "a value with spaces ☃");

    server.stop();
}
