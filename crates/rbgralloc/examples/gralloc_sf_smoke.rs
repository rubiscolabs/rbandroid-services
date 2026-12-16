//! gralloc + SurfaceFlinger for the first-frame evidence: `gralloc_smoke` (rbsm with our VINTF answers + the allocator
//! service) plus `rbsf` as `SurfaceFlinger`/`SurfaceFlingerAIDL`, with a compositor `Host` that prints what rbsf hands it for
//! every buffer: the `GraphicBuffer` header, the fds, the ints of `rubisco_gralloc_handle_v1`, what `RubiscoGralloc` makes of
//! them (`DmabufDesc`) and a pixel it READS from the imported fd (the compositor's view of what the app drew).
//!
//! `gralloc_sf_smoke [--secs N] -- CMD ARGS...`   (tools/android/gralloc/smoke.sh sf)

#[path = "support/declared.rs"]
mod declared;

use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rbbinder::{Parcel, ProcessState, Status};
use rbgralloc::{Allocator, AllocatorService, AutoBacking};
use rbsf::gbuf::{Fence, GrallocLayout, RubiscoGralloc};
use rbsf::host::*;
use rbsf::service::*;

struct LogHost {
    log: Arc<Mutex<Vec<String>>>,
    tx: std::sync::mpsc::Sender<u64>,
}

/// mmap plane 0 of an imported buffer and read the pixel at (x, y) as 4 bytes.
fn read_pixel(i: &ImportBuffer, x: usize, y: usize) -> Option<[u8; 4]> {
    let dd = RubiscoGralloc.parse(&i.buffer).ok()?;
    let h = i.buffer.handle.as_ref()?;
    let p0 = &dd.planes[0];
    let len = p0.offset as usize + p0.stride as usize * dd.height as usize;
    // SAFETY: a shared read mapping of the fd rbsf owns for this buffer; unmapped right away.
    unsafe {
        let m = libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_SHARED, h.fds[p0.fd_index].as_raw_fd(), 0);
        if m == libc::MAP_FAILED {
            return None;
        }
        let o = p0.offset as usize + y * p0.stride as usize + x * 4;
        let px = [*(m as *const u8).add(o), *(m as *const u8).add(o + 1), *(m as *const u8).add(o + 2), *(m as *const u8).add(o + 3)];
        libc::munmap(m, len);
        Some(px)
    }
}

impl Host for LogHost {
    fn apply(&mut self, e: HostEffect) {
        let mut log = self.log.lock().unwrap();
        match e {
            HostEffect::ImportBuffer(i) => {
                let b = &i.buffer;
                let h = b.handle.as_ref();
                log.push(format!(
                    "ImportBuffer layer {} buffer {:#x} frame {}: GraphicBuffer {}x{} stride={} format={} layers={} usage={:#x} gb_id={:#x}; handle fds={} ints={}",
                    i.layer_id, i.buffer_id, i.frame_number, b.width, b.height, b.stride, b.format, b.layer_count, b.usage, b.id,
                    h.map_or(0, |h| h.fds.len()), h.map_or(0, |h| h.ints.len())
                ));
                match RubiscoGralloc.parse(b) {
                    Ok(d) => {
                        log.push(format!(
                            "  {} -> dmabuf {}x{} fourcc={} modifier={:#x} gralloc_id={:#x} protected={} planes={:?}",
                            RubiscoGralloc.name(), d.width, d.height, String::from_utf8_lossy(&d.drm_fourcc.to_le_bytes()), d.modifier, d.gralloc_id, d.protected,
                            d.planes.iter().map(|p| (p.fd_index, p.offset, p.stride, p.size)).collect::<Vec<_>>()
                        ));
                    }
                    Err(e) => log.push(format!("  RubiscoGralloc.parse FAILED: {e}")),
                }
                if let Some(px) = read_pixel(&i, 30, 20) {
                    log.push(format!("  compositor reads pixel (30,20) of the imported fd: r={:#04x} g={:#04x} b={:#04x} a={:#04x}", px[0], px[1], px[2], px[3]));
                }
            }
            HostEffect::Commit(c) => {
                for s in &c.changed {
                    log.push(format!("Commit {}: layer {} '{}' visible={} buffer={}", c.commit_id, s.layer_id, s.name, s.visible, s.buffer.is_some()));
                }
                let _ = self.tx.send(c.commit_id);
            }
            HostEffect::LayerRemoved { layer_id } => log.push(format!("layer {layer_id} removed")),
            _ => {}
        }
    }
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut secs = 120u64;
    while !args.is_empty() && args[0] != "--" {
        match args[0].as_str() {
            "--secs" => {
                secs = args[1].parse().unwrap();
                args.drain(..2);
            }
            o => panic!("unknown option {o}"),
        }
    }
    if !args.is_empty() {
        args.remove(0);
    }
    // SAFETY: single threaded here.
    unsafe { std::env::set_var("RBGRALLOC_TRACE", "1") };
    let bfs = std::env::var("RB_BINDERFS").expect("RB_BINDERFS (run through tools/vm/run.sh)");
    let dev = format!("{bfs}/binder");
    let sm_ps = ProcessState::open(&dev, 4).expect("open binder");
    sm_ps.become_context_manager(Arc::new(rbsm::ServiceManager::with_declared(declared::FragmentDeclared::new(&[], true)))).expect("context manager");
    sm_ps.start_thread_pool();
    let ps = ProcessState::open(&dev, 12).expect("open binder (services)");
    ps.start_thread_pool();
    let svc = AllocatorService::new(Arc::new(Allocator::new(AutoBacking::new())));
    svc.register(&ps.context_manager()).expect("register the allocator");

    let log = Arc::new(Mutex::new(Vec::new()));
    let (tx, rx) = channel();
    let sf = SurfaceFlinger::new(ServerConfig::default(), Box::new(LogHost { log: log.clone(), tx }));
    let cm = ps.context_manager();
    for (name, b) in [(SERVICE_NAME_LEGACY, sf.legacy_service()), (SERVICE_NAME_AIDL, sf.aidl_service())] {
        let mut d = Parcel::new();
        d.write_interface_token("android.os.IServiceManager");
        d.write_str16(name);
        d.write_strong_binder(Some(&b));
        d.write_bool(false);
        d.write_i32(8);
        let mut r = cm.transact(rbsm::tx::ADD_SERVICE, &d, 0).expect("addService");
        Status::read_header(&mut r).expect("addService status");
    }
    eprintln!("gralloc_sf_smoke: allocator + SurfaceFlinger registered");

    let stop = Arc::new(AtomicBool::new(false));
    let driver = {
        let (sf, stop) = (sf.clone(), stop.clone());
        std::thread::spawn(move || {
            let period = 1_000_000_000i64 / 60;
            while !stop.load(Ordering::SeqCst) {
                let t = monotonic_ns();
                sf.vsync(t, t, period);
                while let Ok(c) = rx.try_recv() {
                    sf.frame_presented(c, monotonic_ns(), Fence::NO_FENCE);
                }
                let waiting: Vec<(i32, u64)> = sf.with_core(|c| (1..64).flat_map(|l| c.awaiting_ids(l).into_iter().map(move |b| (l, b))).collect());
                for (l, b) in waiting {
                    sf.buffer_released(l, b, Fence::NO_FENCE);
                }
                std::thread::sleep(Duration::from_nanos(period as u64));
            }
        })
    };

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
                eprintln!("gralloc_sf_smoke: timeout, killed the client");
                break 124;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    std::thread::sleep(Duration::from_millis(300));
    stop.store(true, Ordering::SeqCst);
    let _ = driver.join();
    for l in log.lock().unwrap().iter() {
        eprintln!("[sf host] {l}");
    }
    eprintln!("gralloc_sf_smoke: client exit code {code}");
    std::process::exit(code);
}
