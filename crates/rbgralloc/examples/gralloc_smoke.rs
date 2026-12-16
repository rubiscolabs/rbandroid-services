//! The allocator service + a servicemanager for real Android clients in the rbvm guest.
//!
//! `gralloc_smoke [--secs N] -- CMD ARGS...`
//!
//! Becomes the context manager of `$RB_BINDERFS/binder` (rbsm, whose VINTF answers come from this crate's fragment: AIDL
//! `IAllocator/default` and native `mapper/rubisco`), registers the allocator service, runs CMD (typically
//! `/rbs/smoke /mnt/data --bind ... -- /system/bin/app_process64 ...`, see `tools/android/gralloc/smoke.sh`) and exits with
//! its code, printing what the real libui clients asked of us (`RBGRALLOC_TRACE` lines are on stderr).

#[path = "support/declared.rs"]
mod declared;

use std::sync::Arc;
use std::time::Duration;

use rbbinder::ProcessState;
use rbgralloc::{Allocator, AllocatorService, AutoBacking};

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut secs = 120u64;
    let mut backing_memfd = false;
    while !args.is_empty() && args[0] != "--" {
        match args[0].as_str() {
            "--secs" => {
                secs = args[1].parse().unwrap();
                args.drain(..2);
            }
            "--memfd" => {
                backing_memfd = true;
                args.remove(0);
            }
            o => panic!("unknown option {o}"),
        }
    }
    if !args.is_empty() {
        args.remove(0);
    }
    // SAFETY: single threaded at this point.
    unsafe { std::env::set_var("RBGRALLOC_TRACE", "1") };
    let bfs = std::env::var("RB_BINDERFS").expect("RB_BINDERFS (run through tools/vm/run.sh)");
    let dev = format!("{bfs}/binder");
    let sm_ps = ProcessState::open(&dev, 4).expect("open binder");
    let sm = rbsm::ServiceManager::with_declared(declared::FragmentDeclared::new(&[], true));
    sm_ps.become_context_manager(Arc::new(sm)).expect("context manager");
    sm_ps.start_thread_pool();
    let hal_ps = ProcessState::open(&dev, 8).expect("open binder (hal)");
    hal_ps.start_thread_pool();
    let _ = backing_memfd;
    let svc = AllocatorService::new(Arc::new(Allocator::new(AutoBacking::new())));
    svc.register(&hal_ps.context_manager()).expect("register the allocator");
    eprintln!("gralloc_smoke: allocator registered ({})", rbgralloc::SERVICE_NAME);

    let code = if args.is_empty() {
        std::thread::sleep(Duration::from_secs(secs));
        0
    } else {
        let mut child = std::process::Command::new(&args[0]).args(&args[1..]).spawn().expect("spawn");
        let start = std::time::Instant::now();
        loop {
            if let Some(st) = child.try_wait().unwrap() {
                break st.code().unwrap_or(128);
            }
            if start.elapsed() > Duration::from_secs(secs) {
                let _ = child.kill();
                eprintln!("gralloc_smoke: timeout, killed the client");
                break 124;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    std::thread::sleep(Duration::from_millis(200));
    eprintln!("gralloc_smoke: client exit code {code}");
    std::process::exit(code);
}
