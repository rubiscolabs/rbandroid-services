//! The property service: rules of init's PropertySet, policy by peer credentials, the socket
//! protocols, persistence, hooks, and hostile clients.

mod common;
use common::*;
use rbprops::code::*;
use rbprops::service::{ContextsSource, CtlRequest, InitOptions, ServerHandle};
use rbprops::{Cred, Policy, PropertyReader, PropertyService, ServiceConfig, SystemProperties, client};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Env {
    _d: TempDir,
    dir: PathBuf,
    sock: PathBuf,
    persist: PathBuf,
    svc: Arc<PropertyService>,
    server: ServerHandle,
}

fn setup_with(entries: &[rbprops::PropertyInfoEntry], tweak: impl FnOnce(&mut ServiceConfig)) -> Env {
    let d = TempDir::new("svc");
    let dir = d.join("props");
    let persist = d.join("persist");
    let mut cfg = ServiceConfig { persist_dir: Some(persist.clone()), socket_timeout: Duration::from_millis(400), ..Default::default() };
    tweak(&mut cfg);
    let svc = PropertyService::new(SystemProperties::create(&dir, entries).unwrap(), cfg);
    svc.load_persistent();
    let sock = d.join("sock/property_service");
    let server = svc.serve(&sock, 0o666, None).unwrap();
    Env { _d: d, dir, sock, persist, svc, server }
}

fn setup() -> Env {
    setup_with(&[], |_| {})
}

fn set(e: &Env, n: &str, v: &str) -> u32 {
    client::set_property(&e.sock, n, v).unwrap()
}

#[test]
fn socket_set_update_and_errors() {
    let e = setup();
    assert_eq!(set(&e, "sys.a", "1"), PROP_SUCCESS);
    assert_eq!(set(&e, "sys.a", "2"), PROP_SUCCESS);
    assert_eq!(e.svc.get("sys.a").unwrap(), "2");
    let rd = PropertyReader::open(&e.dir).unwrap();
    assert_eq!(rd.get("sys.a").unwrap(), "2");
    assert_eq!(rd.get("ro.property_service.version").unwrap(), "2");
    // ro write-once
    assert_eq!(set(&e, "ro.x", "1"), PROP_SUCCESS);
    assert_eq!(set(&e, "ro.x", "2"), PROP_ERROR_READ_ONLY_PROPERTY);
    assert_eq!(e.svc.get("ro.x").unwrap(), "1");
    // long values: only ro.*
    assert_eq!(set(&e, "sys.l", &"x".repeat(92)), PROP_ERROR_INVALID_VALUE);
    assert_eq!(set(&e, "sys.l", &"x".repeat(91)), PROP_SUCCESS);
    assert_eq!(set(&e, "ro.l", &"x".repeat(3000)), PROP_SUCCESS);
    assert_eq!(rd.get("ro.l").unwrap().len(), 3000);
    // names
    for bad in ["", ".a", "a.", "a..b", "a b", "a/b", "é.x"] {
        assert_eq!(set(&e, bad, "v"), PROP_ERROR_INVALID_NAME, "{bad:?}");
    }
    // unicode value, empty value
    assert_eq!(set(&e, "sys.u", "héllo ☃"), PROP_SUCCESS);
    assert_eq!(e.svc.get("sys.u").unwrap(), "héllo ☃");
    assert_eq!(set(&e, "sys.u", ""), PROP_SUCCESS);
    assert_eq!(e.svc.get("sys.u").unwrap(), "");
    // legacy protocol: no reply, effect visible after the close
    client::set_property_legacy(&e.sock, "sys.legacy", "old school").unwrap();
    assert_eq!(e.svc.get("sys.legacy").unwrap(), "old school");
    client::set_property_legacy(&e.sock, "ro.x", "changed?").unwrap();
    assert_eq!(e.svc.get("ro.x").unwrap(), "1");
    // value truncation of the legacy protocol: 91 bytes max
    client::set_property_legacy(&e.sock, "sys.legacy2", &"y".repeat(200)).unwrap();
    assert_eq!(e.svc.get("sys.legacy2").unwrap().len(), 91);
}

#[test]
fn types_are_enforced_when_the_contexts_have_them() {
    let entries = vec![
        rbprops::PropertyInfoEntry::exact("sys.flag", "u:object_r:p:s0", "bool"),
        rbprops::PropertyInfoEntry::prefix("sys.num.", "u:object_r:p:s0", "int"),
        rbprops::PropertyInfoEntry::exact("sys.mode", "u:object_r:p:s0", "enum fast slow"),
    ];
    let e = setup_with(&entries, |_| {});
    assert_eq!(set(&e, "sys.flag", "true"), PROP_SUCCESS);
    assert_eq!(set(&e, "sys.flag", "maybe"), PROP_ERROR_INVALID_VALUE);
    assert_eq!(set(&e, "sys.flag", ""), PROP_SUCCESS, "empty always clears");
    assert_eq!(set(&e, "sys.num.x", "-12"), PROP_SUCCESS);
    assert_eq!(set(&e, "sys.num.x", "12a"), PROP_ERROR_INVALID_VALUE);
    assert_eq!(set(&e, "sys.mode", "slow"), PROP_SUCCESS);
    assert_eq!(set(&e, "sys.mode", "medium"), PROP_ERROR_INVALID_VALUE);
    assert_eq!(set(&e, "sys.other", "anything"), PROP_SUCCESS);
    let e2 = setup_with(&entries, |c| c.enforce_types = false);
    assert_eq!(set(&e2, "sys.flag", "maybe"), PROP_SUCCESS);
}

#[test]
fn policy_by_credentials() {
    let e = setup();
    let app = Cred { pid: 100, uid: 10123, gid: 10123 };
    let shell = Cred { pid: 101, uid: 2000, gid: 2000 };
    let system = Cred { pid: 102, uid: 1000, gid: 1000 };
    let radio = Cred { pid: 103, uid: 1001, gid: 1001 };
    let root = Cred { pid: 104, uid: 0, gid: 0 };
    assert_eq!(e.svc.set("sys.x", "1", app).unwrap_err().code, PROP_ERROR_PERMISSION_DENIED);
    assert_eq!(e.svc.set("debug.x", "1", app).unwrap_err().code, PROP_ERROR_PERMISSION_DENIED);
    assert!(e.svc.set("sys.x", "1", system).is_ok());
    assert!(e.svc.set("sys.y", "1", root).is_ok());
    assert!(e.svc.set("debug.shell", "1", shell).is_ok());
    assert_eq!(e.svc.set("sys.shell", "1", shell).unwrap_err().code, PROP_ERROR_PERMISSION_DENIED);
    assert!(e.svc.set("vendor.radio", "1", radio).is_ok());
    assert_eq!(e.svc.set("persist.radio", "1", radio).unwrap_err().code, PROP_ERROR_PERMISSION_DENIED);
    // ctl.* denied to apps with the control code
    e.svc.set_ctl_handler(|_| {});
    assert_eq!(e.svc.set("ctl.start", "x", app).unwrap_err().code, PROP_ERROR_HANDLE_CONTROL_MESSAGE);
    // custom: allow everything
    let open = setup_with(&[], |c| c.policy = Policy::allow_all());
    assert!(open.svc.set("sys.x", "1", app).is_ok());
    let strict = setup_with(&[], |c| c.policy = Policy::root_and_system());
    assert!(strict.svc.set("debug.x", "1", shell).is_err());
    // the real peer credentials: this test runs as some uid; a child with another uid is denied
    if unsafe { libc::geteuid() } == 0 {
        let sock = e.sock.clone();
        let exe = std::env::current_exe().unwrap();
        use std::os::unix::process::CommandExt;
        let out = std::process::Command::new(exe)
            .args(["--exact", "uid_helper", "--nocapture", "--test-threads=1"])
            .env("RBPROPS_HELPER_SOCK", &sock)
            .uid(10123)
            .gid(10123)
            .output();
        match out {
            Ok(o) if o.status.code() == Some(40) => {
                // helper exit code = 20 + (reply == PROP_ERROR_PERMISSION_DENIED): denied
                assert!(e.svc.get("sys.fromapp").is_none());
            }
            Ok(o) if o.status.code() == Some(99) => eprintln!("(uid helper could not run: {})", String::from_utf8_lossy(&o.stderr)),
            Ok(o) => panic!("helper exit {:?}: {}{}", o.status.code(), String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)),
            Err(err) => eprintln!("(cannot exec test binary as uid 10123: {err}; peer-credential check covered by the real-bionic test)"),
        }
    }
}

/// Runs only as the child of `policy_by_credentials` (uid 10123).
#[test]
fn uid_helper() {
    let Ok(sock) = std::env::var("RBPROPS_HELPER_SOCK") else { return };
    match client::set_property(Path::new(&sock), "sys.fromapp", "1") {
        Ok(PROP_ERROR_PERMISSION_DENIED) => std::process::exit(40),
        Ok(c) => std::process::exit(c as i32 + 1),
        Err(_) => std::process::exit(99),
    }
}

#[test]
fn ctl_and_powerctl_and_hooks() {
    let e = setup();
    // no handler: refused
    assert_eq!(set(&e, "ctl.start", "svc"), PROP_ERROR_HANDLE_CONTROL_MESSAGE);
    let ctl: Arc<Mutex<Vec<CtlRequest>>> = Default::default();
    let ch: Arc<Mutex<Vec<(String, String)>>> = Default::default();
    {
        let c = ctl.clone();
        e.svc.set_ctl_handler(move |r| c.lock().unwrap().push(r.clone()));
        let c = ch.clone();
        e.svc.on_property_change(move |n, v| c.lock().unwrap().push((n.into(), v.into())));
    }
    assert_eq!(set(&e, "ctl.start", "zygote"), PROP_SUCCESS);
    assert_eq!(set(&e, "ctl.stop", "zygote"), PROP_SUCCESS);
    assert_eq!(set(&e, "ctl.restart", "surfaceflinger"), PROP_SUCCESS);
    assert_eq!(set(&e, "ctl.interface_start", "aidl/x"), PROP_SUCCESS);
    let got: Vec<_> = ctl.lock().unwrap().iter().map(|r| (r.msg.clone(), r.arg.clone())).collect();
    assert_eq!(
        got,
        vec![("start".into(), "zygote".into()), ("stop".into(), "zygote".into()), ("restart".into(), "surfaceflinger".into()), ("interface_start".into(), "aidl/x".into())]
    );
    assert!(e.svc.get("ctl.start").is_none(), "ctl.* is never stored");
    assert!(ch.lock().unwrap().is_empty(), "ctl is not a property change");
    // sys.powerctl: accepted, hook fires, nothing stored
    assert_eq!(set(&e, "sys.powerctl", "reboot,test"), PROP_SUCCESS);
    assert!(e.svc.get("sys.powerctl").is_none());
    assert_eq!(set(&e, "sys.powerctl", "reboot,userspace"), PROP_ERROR_INVALID_VALUE);
    // hooks: in order, once per change, also for updates
    set(&e, "sys.h", "1");
    set(&e, "sys.h", "2");
    set(&e, "ro.h", "3");
    set(&e, "ro.h", "4"); // refused: no event
    let evs = ch.lock().unwrap().clone();
    assert_eq!(
        evs,
        vec![
            ("sys.powerctl".to_string(), "reboot,test".to_string()),
            ("sys.h".into(), "1".into()),
            ("sys.h".into(), "2".into()),
            ("ro.h".into(), "3".into()),
        ]
    );
    // a hook may call back into the service (events are queued, not recursed)
    let svc = e.svc.clone();
    e.svc.on_property_change(move |n, v| {
        if n == "sys.trigger" && v == "go" {
            svc.init_set("sys.triggered", "yes").unwrap();
        }
    });
    set(&e, "sys.trigger", "go");
    assert_eq!(e.svc.get("sys.triggered").unwrap(), "yes");
    let evs = ch.lock().unwrap().clone();
    let pos = |n: &str| evs.iter().position(|(a, _)| a == n).unwrap();
    assert!(pos("sys.trigger") < pos("sys.triggered"));
}

#[test]
fn persistence() {
    let e = setup();
    assert_eq!(e.svc.get("ro.persistent_properties.ready").unwrap(), "true");
    assert_eq!(set(&e, "persist.sys.locale", "fr-FR"), PROP_SUCCESS);
    assert_eq!(set(&e, "persist.sys.locale", "de-DE"), PROP_SUCCESS);
    assert_eq!(set(&e, "next_boot.x", "1"), PROP_SUCCESS);
    assert_eq!(set(&e, "sys.not.persisted", "1"), PROP_SUCCESS);
    assert_eq!(std::fs::read_to_string(e.persist.join("persist.sys.locale")).unwrap(), "de-DE");
    assert!(e.persist.join("next_boot.x").exists());
    assert!(!e.persist.join("sys.not.persisted").exists());
    // init's own sets are not persisted
    e.svc.init_set("persist.sys.init", "x").unwrap();
    assert!(!e.persist.join("persist.sys.init").exists());
    // "reboot": a new service over a new directory loads the store
    let d2 = TempDir::new("svc2");
    let cfg = ServiceConfig { persist_dir: Some(e.persist.clone()), ..Default::default() };
    let svc2 = PropertyService::new(SystemProperties::create(&d2.join("p"), &[]).unwrap(), cfg);
    assert_eq!(svc2.get("persist.sys.locale"), None, "not loaded before load_persistent");
    assert_eq!(svc2.load_persistent(), 2);
    assert_eq!(svc2.get("persist.sys.locale").unwrap(), "de-DE");
    assert_eq!(svc2.get("next_boot.x").unwrap(), "1");
}

fn raw(e: &Env) -> UnixStream {
    let s = UnixStream::connect(&e.sock).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    s
}

fn read_reply(s: &mut UnixStream) -> Option<u32> {
    let mut b = [0u8; 4];
    s.read_exact(&mut b).ok()?;
    Some(u32::from_le_bytes(b))
}

#[test]
fn hostile_and_broken_clients() {
    let e = setup();
    // unknown command
    let mut s = raw(&e);
    s.write_all(&0x1234u32.to_le_bytes()).unwrap();
    assert_eq!(read_reply(&mut s), Some(PROP_ERROR_INVALID_CMD));
    // SETPROP2 with a huge length: READ_DATA
    let mut s = raw(&e);
    s.write_all(&PROP_MSG_SETPROP2.to_le_bytes()).unwrap();
    s.write_all(&0x10000u32.to_le_bytes()).unwrap();
    assert_eq!(read_reply(&mut s), Some(PROP_ERROR_READ_DATA));
    // truncated frame then silence: times out (400ms in this config) with READ_DATA
    let mut s = raw(&e);
    s.write_all(&PROP_MSG_SETPROP2.to_le_bytes()).unwrap();
    s.write_all(&10u32.to_le_bytes()).unwrap();
    s.write_all(b"abc").unwrap();
    assert_eq!(read_reply(&mut s), Some(PROP_ERROR_READ_DATA));
    // client that connects and closes / sends half a command word
    drop(raw(&e));
    let mut s = raw(&e);
    s.write_all(&[1, 0]).unwrap();
    drop(s);
    // invalid UTF-8 value / name
    let mut s = raw(&e);
    let frame = |n: &[u8], v: &[u8]| {
        let mut f = PROP_MSG_SETPROP2.to_le_bytes().to_vec();
        f.extend((n.len() as u32).to_le_bytes());
        f.extend(n);
        f.extend((v.len() as u32).to_le_bytes());
        f.extend(v);
        f
    };
    s.write_all(&frame(b"sys.bad", &[0xff, 0xfe])).unwrap();
    assert_eq!(read_reply(&mut s), Some(PROP_ERROR_INVALID_VALUE));
    let mut s = raw(&e);
    s.write_all(&frame(&[b's', 0xff], b"v")).unwrap();
    assert_eq!(read_reply(&mut s), Some(PROP_ERROR_INVALID_NAME));
    let mut s = raw(&e);
    s.write_all(&frame(b"sys.nul", b"a\0b")).unwrap();
    assert_eq!(read_reply(&mut s), Some(PROP_ERROR_INVALID_VALUE));
    // byte at a time delivery works
    let mut s = raw(&e);
    for b in frame(b"sys.slow", b"drip") {
        s.write_all(&[b]).unwrap();
        s.flush().unwrap();
    }
    assert_eq!(read_reply(&mut s), Some(PROP_SUCCESS));
    assert_eq!(e.svc.get("sys.slow").unwrap(), "drip");
    // random garbage frames never kill the service
    let mut rng = Rng(7);
    for i in 0..150 {
        let mut s = raw(&e);
        let n = rng.below(60);
        let mut f: Vec<u8> = (0..n).map(|_| rng.next() as u8).collect();
        if i % 2 == 0 && f.len() >= 4 {
            f[..4].copy_from_slice(&PROP_MSG_SETPROP2.to_le_bytes());
            if f.len() >= 8 {
                let l = (rng.below(40)) as u32;
                f[4..8].copy_from_slice(&l.to_le_bytes());
            }
        }
        let _ = s.write_all(&f);
        let _ = s.shutdown(std::net::Shutdown::Write);
        let mut sink = Vec::new();
        let _ = s.read_to_end(&mut sink);
    }
    assert_eq!(set(&e, "sys.alive", "yes"), PROP_SUCCESS);
}

#[test]
fn many_concurrent_clients() {
    let e = setup();
    let sock = e.sock.clone();
    let hs: Vec<_> = (0..8)
        .map(|t| {
            let sock = sock.clone();
            std::thread::spawn(move || {
                for i in 0..40 {
                    assert_eq!(client::set_property(&sock, &format!("sys.c{t}.p{i}"), &format!("{t}-{i}")).unwrap(), PROP_SUCCESS);
                    assert_eq!(client::set_property(&sock, &format!("sys.c{t}.p{i}"), "upd").unwrap(), PROP_SUCCESS);
                }
            })
        })
        .collect();
    for h in hs {
        h.join().unwrap();
    }
    let rd = PropertyReader::open(&e.dir).unwrap();
    for t in 0..8 {
        for i in 0..40 {
            assert_eq!(rd.get(&format!("sys.c{t}.p{i}")).unwrap(), "upd");
        }
    }
}

#[test]
fn server_stop_removes_socket_and_rebinds() {
    let mut e = setup();
    assert!(e.sock.exists());
    e.server.stop();
    assert!(!e.sock.exists());
    assert!(client::set_property(&e.sock, "sys.x", "1").is_err());
    let _s2 = e.svc.serve(&e.sock, 0o666, None).unwrap();
    assert_eq!(set(&e, "sys.x", "1"), PROP_SUCCESS);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&e.sock).unwrap().permissions().mode() & 0o777, 0o666);
}

#[test]
fn from_dirs_with_a_fake_rootfs() {
    let d = TempDir::new("rootfs");
    let root = d.join("root");
    let w = |p: &str, s: &str| {
        let f = root.join(p);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, s).unwrap();
    };
    w("system/build.prop", "ro.build.id=SYS\nro.product.system.brand=sysbrand\nro.product.system.name=sysname\nro.product.system.device=sysdev\nro.product.system.model=sysmodel\nro.product.system.manufacturer=sysmanu\nro.build.version.release_or_codename=16\nro.build.version.incremental=7\nro.build.type=user\nro.build.tags=rel\nro.override.me=system\nro.system.product.cpu.abilist64=x86_64\nro.system.product.cpu.abilist32=x86\nimport /system/extra.prop ro.extra.*\nimport /vendor/${ro.boot.hardware}.prop\n");
    w("system/extra.prop", "ro.extra.a=1\nro.notimported=2\n");
    w("system_ext/etc/build.prop", "ro.system_ext.x=1\n");
    w("vendor/build.prop", "ro.vendor.x=v\nro.override.me=vendor\nro.product.vendor.brand=vendorbrand\n");
    w("vendor/ranchu.prop", "ro.vendor.hwspecific=yes\n");
    w("product/etc/build.prop", "ro.override.me=product\nro.product.product.name=prodname\nro.debuggable=1\n");
    // legacy odm layout: /odm/build.prop for an old partition
    w("odm/build.prop", "ro.odm.build.version.sdk=27\nro.odm.legacy=1\n");
    w("system/etc/selinux/plat_property_contexts", "ro.build. u:object_r:build_prop:s0\npersist.sys. u:object_r:system_prop:s0\nsys.flag u:object_r:system_prop:s0 exact bool\n");
    let opts = InitOptions {
        cmdline: Some("androidboot.hardware=ranchu androidboot.serialno=S1 quiet".into()),
        bootconfig: Some("androidboot.slot = \"a\"\n".into()),
        contexts: ContextsSource::Auto,
        overrides: vec![("ro.cli.override".into(), "yes".into())],
        ..Default::default()
    };
    let (svc, report) = PropertyService::from_dirs(&root, &d.join("dev/__properties__"), &opts).unwrap();
    let g = |n: &str| svc.get(n);
    assert_eq!(g("ro.build.id").as_deref(), Some("SYS"));
    assert_eq!(g("ro.override.me").as_deref(), Some("product"), "later partition wins, even for ro.*");
    assert_eq!(g("ro.extra.a").as_deref(), Some("1"));
    assert_eq!(g("ro.notimported"), None, "import filter");
    assert_eq!(g("ro.vendor.hwspecific").as_deref(), Some("yes"), "import with ${{ro.boot.hardware}}");
    assert_eq!(g("ro.odm.legacy").as_deref(), Some("1"), "legacy /odm/build.prop for a partition at sdk 27");
    assert_eq!(g("ro.boot.hardware").as_deref(), Some("ranchu"));
    assert_eq!(g("ro.boot.slot").as_deref(), Some("a"));
    assert_eq!(g("ro.serialno").as_deref(), Some("S1"));
    assert_eq!(g("ro.hardware").as_deref(), Some("ranchu"));
    assert_eq!(g("ro.bootmode").as_deref(), Some("unknown"));
    assert_eq!(g("ro.revision").as_deref(), Some("0"));
    assert_eq!(g("ro.cli.override").as_deref(), Some("yes"));
    // derived
    assert_eq!(g("ro.product.brand").as_deref(), Some("vendorbrand"), "order product,odm,vendor,system_ext,system");
    assert_eq!(g("ro.product.name").as_deref(), Some("prodname"));
    assert_eq!(g("ro.product.model").as_deref(), Some("sysmodel"));
    assert_eq!(g("ro.build.product").as_deref(), Some("sysdev"));
    assert_eq!(g("ro.build.fingerprint").as_deref(), Some("vendorbrand/prodname/sysdev:16/SYS/7:user/rel"));
    assert_eq!(g("ro.product.cpu.abilist").as_deref(), Some("x86_64,x86"));
    assert_eq!(g("ro.product.cpu.abilist32").as_deref(), Some("x86"));
    assert_eq!(g("persist.sys.usb.config").as_deref(), Some("adb"), "debuggable adds adb");
    assert_eq!(g("ro.property_service.version").as_deref(), Some("2"));
    assert!(g("ro.boot.hardware.cpu.pagesize").is_some());
    assert!(report.areas >= 3 && report.properties > 30, "{report:?}");
    // typed property from plat_property_contexts: rejected by the service
    assert_eq!(svc.set("sys.flag", "nope", Cred::INIT).unwrap_err().code, PROP_ERROR_INVALID_VALUE);
    // the directory is readable by an independent reader
    let rd = PropertyReader::open(&d.join("dev/__properties__")).unwrap();
    assert_eq!(rd.get("ro.build.id").unwrap(), "SYS");
    assert_eq!(rd.list().len(), report.properties);
}

#[test]
fn rootfs_symlinks_are_resolved_inside_the_root() {
    let d = TempDir::new("links");
    let root = d.join("root");
    std::fs::create_dir_all(root.join("real/etc")).unwrap();
    std::fs::write(root.join("real/etc/build.prop"), "ro.x=1\n").unwrap();
    std::os::unix::fs::symlink("/real", root.join("vendor")).unwrap(); // absolute: means <root>/real
    let p = rbprops::load::resolve_in_root(&root, "/vendor/etc/build.prop").unwrap();
    assert_eq!(std::fs::read_to_string(p).unwrap(), "ro.x=1\n");
    std::os::unix::fs::symlink("/loop2", root.join("loop1")).unwrap();
    std::os::unix::fs::symlink("/loop1", root.join("loop2")).unwrap();
    assert!(rbprops::load::resolve_in_root(&root, "/loop1/x").is_none());
}

#[test]
fn platform_apps_may_set_the_debug_tracing_markers() {
    // SystemUI's WM Shell sets debug.tracing.desktop_mode_visible_tasks on start and crashes when the set is refused
    let p = Policy::default_policy();
    assert!(p.allows(10035, "debug.tracing.desktop_mode_visible_tasks"));
    assert!(!p.allows(10035, "debug.foo"));
    assert!(!p.allows(10035, "ro.x"));
}
