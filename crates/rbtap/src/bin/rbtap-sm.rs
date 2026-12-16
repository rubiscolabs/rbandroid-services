//! `rbtap-sm`: a service manager in tap mode. Becomes the context manager of a binder device with
//! a minimal registry; every service looked up through it is a tap that logs the whole
//! conversation (JSON lines, the `rbtap` recording format) and forwards it to the real service.
//!
//! usage: rbtap-sm [--device /dev/binder] [-o FILE|-] [--spoof-uid] [--query-pid] [--threads N]
//!
//! (The real service manager of the project, `rbsm`, gets the same behaviour by wrapping its
//! `ServiceManager` in `rbtap::tap::TapServiceManager`; this binary exists to record against a
//! stock userland without depending on it.) See docs/core/rbtap.md for what a tap cannot preserve
//! (the caller's pid).

use std::sync::Arc;

use rbbinder::ProcessState;
use rbtap::minism::MiniSm;
use rbtap::tap::{JsonlSink, TapFactory, TapOptions, TapServiceManager, TapSink};

fn usage() -> ! {
    eprintln!("usage: rbtap-sm [--device /dev/binder] [-o FILE|-] [--spoof-uid] [--query-pid] [--threads N]");
    std::process::exit(2)
}

fn main() {
    let mut device = String::from("/dev/binder");
    let mut out = String::from("-");
    let mut opts = TapOptions::default();
    let mut threads = 16u32;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--device" => device = args.next().unwrap_or_else(|| usage()),
            "-o" => out = args.next().unwrap_or_else(|| usage()),
            "--spoof-uid" => opts.spoof_uid = true,
            "--query-pid" => opts.query_pid = true,
            "--threads" => threads = args.next().and_then(|n| n.parse().ok()).unwrap_or_else(|| usage()),
            _ => usage(),
        }
    }
    let sink: Arc<dyn TapSink> = if out == "-" {
        Arc::new(JsonlSink::new(std::io::stdout()))
    } else {
        Arc::new(JsonlSink::create(&out).unwrap_or_else(|e| {
            eprintln!("rbtap-sm: cannot create {out}: {e}");
            std::process::exit(1)
        }))
    };
    let ps = ProcessState::open(&device, threads).unwrap_or_else(|e| {
        eprintln!("rbtap-sm: cannot open {device}: {e}");
        std::process::exit(1)
    });
    let factory = TapFactory::new(sink, opts);
    let sm = TapServiceManager::new(Arc::new(MiniSm::new()), factory);
    if let Err(e) = ps.become_context_manager(Arc::new(sm)) {
        eprintln!("rbtap-sm: cannot become the context manager of {device}: {e}");
        std::process::exit(1);
    }
    eprintln!("rbtap-sm: tapping {device}, recording to {out}");
    ps.start_thread_pool();
    ps.join_thread_pool();
}
