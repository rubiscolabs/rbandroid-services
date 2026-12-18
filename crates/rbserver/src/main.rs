//! `rbserver [--device /dev/binder] [--data /data] [--root /]`: the Rubisco system server. Registers every system service
//! with the service manager of a binder device and serves them (one process, one thread pool; docs/SYSTEM.md).
//!
//! `--stubs` serves only the catch-all stubs for the whole roster (what stages 1-4 of docs/BOOT.md run).

use std::sync::Arc;

use rbbinder::ProcessState;
use rbserver::system::{Options, System};
use rbserver::{Server, stub::TraceLog};

fn usage() -> ! {
    eprintln!(
        "usage: rbserver [--device /dev/binder] [--data /data] [--root /] [--stubs] [--zygote-socket PATH] [--bg-allow PKG]...\n               [--display WxH@DPI] [--confirm accept|prompt] [--no-scan] [--quiet] [--property-socket PATH]\n               [--google none|microg|image] [--google-src DIR] [--google-store fakestore|none] [--location-host HOST:PORT]\n               [--start-concurrency N]   (bounded process start queue, default 3, 0 = unbounded)\n               [--insets-profile phone|desktop|file:PATH|shell] [--insets-ctl FILE] [--pip-ctl FILE] [--insets-debug] [--no-starting-window]   (the device's safe area for apps, docs/core/rbshell.md 5.8)
               [--wayland] [--desktop-dir DIR] [--shell-bus | --no-shell-bus]   (--shell-bus = RB_SHELL=1: the Rubisco shell over the session D-Bus, docs/SYSTEM.md)"
    );
    std::process::exit(2);
}

fn main() {
    let mut o = Options::default();
    o.wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    o.shell_bus = rbserver::shellglue::enabled_by_env();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = |n: &str| args.next().unwrap_or_else(|| {
            eprintln!("rbserver: {n} needs a value");
            usage()
        });
        match a.as_str() {
            "--device" => o.device = val("--device"),
            "--data" => o.data = val("--data"),
            "--root" => o.root = val("--root"),
            "--stubs" => o.stubs_only = true,
            "--zygote-socket" => o.zygote_socket = val("--zygote-socket"),
            "--bg-allow" => o.bg_allow.push(val("--bg-allow")),
            "--property-socket" => o.property_socket = val("--property-socket"),
            "--no-scan" => o.no_scan = true,
            // Rubisco's Google services policy (docs/GOOGLE.md): none | microg | image; unset = microg when the pinned sources exist
            "--google" => match rbserver::google::Mode::parse(&val("--google")) {
                Some(m) => o.google = Some(m),
                None => usage(),
            },
            "--google-src" => o.google_src = val("--google-src"),
            "--location-host" => o.location_host = Some(val("--location-host")),
            "--google-store" => match val("--google-store").as_str() {
                "fakestore" => o.google_fake_store = true,
                "none" => o.google_fake_store = false,
                _ => usage(),
            },
            "--quiet" => o.verbose = false,
            "--wayland" => o.wayland = true,
            "--shell-bus" => o.shell_bus = true,
            "--no-shell-bus" => o.shell_bus = false,
            "--desktop-dir" => o.desktop_dir = Some(val("--desktop-dir")),
            "--insets-profile" => match rbserver::insetsglue::Profile::parse(&val("--insets-profile")) {
                Ok(p) => o.insets_profile = Some(p),
                Err(e) => {
                    eprintln!("rbserver: {e}");
                    usage()
                }
            },
            "--insets-ctl" => o.insets_ctl = Some(val("--insets-ctl")),
            "--pip-ctl" => o.pip_ctl = Some(val("--pip-ctl")),
            "--insets-debug" => o.insets_debug = true,
            "--text-input" => match val("--text-input").as_str() {
                "on" => o.text_input = Some(true),
                "off" => o.text_input = Some(false),
                _ => usage(),
            },
            "--no-starting-window" => o.no_starting_window = true,
            "--confirm" => match val("--confirm").as_str() {
                "accept" => o.auto_confirm = true,
                "prompt" => o.auto_confirm = false,
                _ => usage(),
            },
            "--start-concurrency" => unsafe { std::env::set_var("RB_AM_START_CONCURRENCY", val("--start-concurrency")) }, // the bounded process start queue (F53); 0 = unbounded
            "--sf-debug" => unsafe { std::env::set_var("RBSF_DEBUG", "1") }, // before any thread exists
            "--display" => {
                let v = val("--display");
                let p: Vec<i32> = v.split(['x', '@']).filter_map(|x| x.parse().ok()).collect();
                if p.len() != 3 {
                    usage()
                }
                o.display = (p[0], p[1], p[2]);
            }
            "-h" | "--help" => usage(),
            other => {
                eprintln!("rbserver: unknown argument {other}");
                std::process::exit(2);
            }
        }
    }
    let ps = ProcessState::open(&o.device, 31).unwrap_or_else(|e| {
        eprintln!("rbserver: cannot open {}: {e}", o.device);
        std::process::exit(1);
    });
    rbserver::threaddump::install(); // kill -USR2: backtrace of every thread (docs/SYSTEM.md F35)
    ps.start_thread_pool();
    let log = Arc::new(match std::env::var_os("RB_TRACE_FILE") {
        Some(p) => TraceLog::to(Box::new(std::fs::File::create(p).expect("RB_TRACE_FILE"))),
        None => TraceLog::stderr(),
    });
    if o.stubs_only {
        let server = Server::build(log);
        match server.register_all(&ps.context_manager()) {
            Ok(n) => eprintln!("rbserver: registered {n} stub services on {}", o.device),
            Err(e) => {
                eprintln!("rbserver: {e}");
                std::process::exit(1);
            }
        }
        ps.join_thread_pool();
        return;
    }
    eprintln!("rbserver: uid {} pid {}: device {}, data {}, root {}", unsafe { libc::getuid() }, std::process::id(), o.device, o.data, o.root);
    match System::start(&ps, o, log) {
        Ok(sys) => {
            eprintln!("rbserver: registered {} services", sys.registered());
            std::mem::forget(sys);
            ps.join_thread_pool();
        }
        Err(e) => {
            eprintln!("rbserver: FATAL: {e}");
            std::process::exit(1);
        }
    }
}
