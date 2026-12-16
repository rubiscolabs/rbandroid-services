//! The daemon: command line, wiring of the real filesystem / fork-exec / binder, serving.
//!
//! `rbinstalld --device /dev/binder --data /data`: opens the binder device, builds the real
//! [`Installd`] (real filesystem, real fork/exec), registers `android.os.IInstalld` as service
//! `installd` with the servicemanager and serves requests. It is meant to run as root (it chowns
//! app dirs and drops privileges for dex2oat/profman itself).
//!
//! Options:
//!   --device PATH       binder device (default /dev/binder)
//!   --data DIR          the data root, ANDROID_DATA (default /data, or $ANDROID_DATA)
//!   --root DIR          ANDROID_ROOT (default /system, or $ANDROID_ROOT)
//!   --prop KEY=VALUE    a system property (repeatable); dalvik.vm.* decide dex2oat flags
//!   --props-file FILE   properties from a build.prop style file
//!   --init-layout       create the /data skeleton init.rc and vold would (user 0)
//!   --threads N         binder threads (default 8)
//!   --no-register       do not register with the servicemanager (tests)

use std::sync::Arc;

use rbbinder::{ProcessState, SpIBinder};
use crate::exec::RealSpawner;
use crate::fs::RealFs;
use crate::layout::Layout;
use crate::props::{MapProps, Properties};
use crate::service::{register, InstalldService};
use crate::Installd;

fn usage() -> ! {
    eprintln!("usage: rbinstalld [--device /dev/binder] [--data /data] [--root /system] [--prop K=V]... [--props-file F] [--init-layout] [--threads N] [--no-register]");
    std::process::exit(2);
}

/// Runs the daemon with the given command line (without the program name); returns the exit code
/// if it ever returns (it serves requests until the binder device closes).
pub fn run(args: Vec<String>) -> i32 {
    let mut device = "/dev/binder".to_string();
    let mut data = std::env::var("ANDROID_DATA").unwrap_or_else(|_| "/data".into());
    let mut root = std::env::var("ANDROID_ROOT").unwrap_or_else(|_| "/system".into());
    let mut threads = 8u32;
    let mut init_layout = false;
    let mut do_register = true;
    let props = MapProps::new();
    let mut args = args.into_iter();
    while let Some(a) = args.next() {
        let mut val = |name: &str| args.next().unwrap_or_else(|| {
            eprintln!("rbinstalld: {name} needs a value");
            usage()
        });
        match a.as_str() {
            "--device" => device = val("--device"),
            "--data" => data = val("--data"),
            "--root" => root = val("--root"),
            "--threads" => threads = val("--threads").parse().unwrap_or_else(|_| usage()),
            "--prop" => {
                let kv = val("--prop");
                match kv.split_once('=') {
                    Some((k, v)) => props.set(k, v),
                    None => usage(),
                }
            }
            "--props-file" => {
                let f = val("--props-file");
                match std::fs::read_to_string(&f) {
                    Ok(t) => props.load_text(&t),
                    Err(e) => {
                        eprintln!("rbinstalld: cannot read {f}: {e}");
                        return 1;
                    }
                }
            }
            "--init-layout" => init_layout = true,
            "--no-register" => do_register = false,
            "-h" | "--help" => usage(),
            other => {
                eprintln!("rbinstalld: unknown option {other}");
                usage()
            }
        }
    }

    let mut layout = Layout::new(&data);
    layout.android_root = root.trim_end_matches('/').to_string();
    if let Ok(asec) = std::env::var("ASEC_MOUNTPOINT") {
        layout.asec = asec;
    }
    layout.allow_test_uuid = props.get_or_default("ro.debuggable");

    let installd = Installd::new(layout, Arc::new(RealFs), Arc::new(props), Arc::new(RealSpawner), Arc::new(RealSpawner));
    if init_layout && let Err(e) = installd.init_layout(0) {
        eprintln!("rbinstalld: could not set up the layout: {e}");
        return 1;
    }
    if let Err(e) = installd.initialize_directories() {
        eprintln!("rbinstalld: could not create directories: {e}");
        return 1;
    }
    let _ = installd.invalidate_mounts();

    let ps = match ProcessState::open(&device, threads) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("rbinstalld: cannot open {device}: {e}");
            return 1;
        }
    };
    let service = SpIBinder::new_local(InstalldService::new(Arc::new(installd)));
    if do_register {
        if let Err(e) = register(&ps.context_manager(), &service) {
            eprintln!("rbinstalld: unable to register service installd: {e}");
            return 1;
        }
    }
    eprintln!("rbinstalld: installd firing up (device {device}, data {data})");
    ps.start_thread_pool();
    ps.join_thread_pool();
    eprintln!("rbinstalld: shutting down");
    0
}
