//! `rbgralloc-hal`: registers `android.hardware.graphics.allocator.IAllocator/default` in the service manager of a binder
//! device and serves it. The mapper library (`mapper.rubisco.so`) it names (`getIMapperLibrarySuffix` = "rubisco") must be
//! installed as `/vendor/lib64/hw/mapper.rubisco.so` (docs/core/rbgralloc.md).
//!
//! ```text
//! rbgralloc-hal [--device /dev/binder] [--backing auto|memfd|dma-heap] [--threads N] [--uid U] [--gid G] [--trace]
//! ```
//! `--uid/--gid` drop privileges after the binder device is open (the VM boot starts it as root).

use std::sync::Arc;

use rbbinder::ProcessState;
use rbgralloc::{Allocator, AllocatorService, AutoBacking, Backing, DmaHeapBacking, MemfdBacking};

fn usage() -> ! {
    eprintln!("usage: rbgralloc-hal [--device /dev/binder] [--backing auto|memfd|dma-heap] [--threads N] [--uid U] [--gid G] [--trace]");
    std::process::exit(2);
}

fn main() {
    let mut device = std::env::var("RBGRALLOC_DEVICE").unwrap_or_else(|_| "/dev/binder".into());
    let mut backing = std::env::var("RBGRALLOC_BACKING").unwrap_or_else(|_| "auto".into());
    let mut threads = 8u32;
    let (mut uid, mut gid): (Option<u32>, Option<u32>) = (None, None);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = || args.next().unwrap_or_else(|| usage());
        match a.as_str() {
            "--device" => device = val(),
            "--backing" => backing = val(),
            "--threads" => threads = val().parse().unwrap_or_else(|_| usage()),
            "--uid" => uid = Some(val().parse().unwrap_or_else(|_| usage())),
            "--gid" => gid = Some(val().parse().unwrap_or_else(|_| usage())),
            "--trace" => unsafe { std::env::set_var("RBGRALLOC_TRACE", "1") },
            _ => usage(),
        }
    }
    let b: Box<dyn Backing> = match backing.as_str() {
        "auto" => Box::new(AutoBacking::new()),
        "memfd" => Box::new(MemfdBacking),
        "dma-heap" => Box::new(DmaHeapBacking::system().unwrap_or_else(|| {
            eprintln!("rbgralloc-hal: /dev/dma_heap/system is not available");
            std::process::exit(1)
        })),
        _ => usage(),
    };
    struct Dyn(Box<dyn Backing>);
    impl Backing for Dyn {
        fn kind(&self) -> &'static str {
            self.0.kind()
        }
        fn allocate(&self, len: u64, label: &str) -> std::io::Result<std::os::fd::OwnedFd> {
            self.0.allocate(len, label)
        }
    }
    let alloc = Arc::new(Allocator::new(Dyn(b)));
    let ps = ProcessState::open(&device, threads).unwrap_or_else(|e| {
        eprintln!("rbgralloc-hal: cannot open {device}: {e}");
        std::process::exit(1);
    });
    // SAFETY: plain syscalls, only before any thread but the binder pool exists... the pool is started below.
    unsafe {
        if let Some(g) = gid {
            if libc::setgid(g) != 0 {
                eprintln!("rbgralloc-hal: setgid({g}) failed");
                std::process::exit(1);
            }
        }
        if let Some(u) = uid {
            if libc::setuid(u) != 0 {
                eprintln!("rbgralloc-hal: setuid({u}) failed");
                std::process::exit(1);
            }
        }
    }
    let svc = AllocatorService::new(alloc.clone());
    ps.start_thread_pool();
    if let Err(e) = svc.register(&ps.context_manager()) {
        eprintln!("rbgralloc-hal: cannot register {} in the service manager of {device}: {e}", rbgralloc::SERVICE_NAME);
        std::process::exit(1);
    }
    eprintln!("rbgralloc-hal: serving {} on {device} (backing {}, mapper suffix \"{}\")", rbgralloc::SERVICE_NAME, alloc.backing_kind(), rbgralloc::MAPPER_SUFFIX);
    ps.join_thread_pool();
}
