//! A SurfaceFlinger replacement for real Android clients in the rbvm guest.
//!
//! `smoke_server [--secs N] [--vsync-hz H] -- CMD ARGS...`
//!
//! Becomes the context manager of `$RB_BINDERFS/binder` (rbsm), registers `SurfaceFlinger` and
//! `SurfaceFlingerAIDL`, drives vsync from a thread, plays the compositor (every commit is
//! "presented" at once, every displaced buffer "released" at once), runs CMD (typically
//! `/rbs/smoke /mnt/data ... -- /system/bin/screencap ...`, see `tests/smoke_libgui.sh`) and
//! prints what the real libgui client did to us. Exit code: CMD's.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rbbinder::{Parcel, ProcessState, Status};
use rbsf::gbuf::Fence;
use rbsf::host::*;
use rbsf::service::*;

/// rbsm answers `getService2`/`checkService2` without the non-null marker the C++ stub writes
/// before a returned parcelable (`writeParcelable(_aidl_return)`: `[1][tag][1][size][binder, bool]`),
/// which real libbinder rejects (UNEXPECTED_NULL). Until that is fixed in rbsm, wrap it here.
struct ServiceManagerShim(Arc<rbsm::ServiceManager>);

impl rbbinder::Remotable for ServiceManagerShim {
    fn descriptor(&self) -> String {
        rbsm::DESCRIPTOR.into()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> i32 {
        if code != rbsm::tx::GET_SERVICE2 && code != rbsm::tx::CHECK_SERVICE2 {
            return self.0.on_transact(code, data, reply, flags);
        }
        if !data.enforce_interface(rbsm::DESCRIPTOR) {
            return -74;
        }
        let name = data.read_str16().unwrap_or_default();
        let mut req = Parcel::new();
        req.write_interface_token(rbsm::DESCRIPTOR);
        req.write_str16(&name);
        let inner: Arc<dyn rbbinder::Remotable> = self.0.clone();
        let mut r = rbbinder::SpIBinder::Local(inner).transact(rbsm::tx::GET_SERVICE, &req, 0).expect("inner getService");
        Status::read_header(&mut r).expect("inner status");
        let b = r.read_strong_binder().expect("inner binder");
        reply.write_no_exception();
        reply.write_i32(1); // writeParcelable(Service)
        reply.write_i32(0); // union tag: serviceWithMetadata
        reply.write_i32(1); // writeParcelable(ServiceWithMetadata)
        let start = reply.begin_parcelable();
        reply.write_strong_binder(b.as_ref());
        reply.write_bool(false);
        reply.end_parcelable(start);
        0
    }
}

struct LogHost {
    log: Arc<Mutex<Vec<String>>>,
    tx: std::sync::mpsc::Sender<Job>,
}

enum Job {
    Present(u64),
}

impl Host for LogHost {
    fn apply(&mut self, e: HostEffect) {
        let mut log = self.log.lock().unwrap();
        match e {
            HostEffect::ImportBuffer(i) => {
                log.push(format!("import layer {} buffer {:#x} {}x{} frame {}", i.layer_id, i.buffer_id, i.buffer.width, i.buffer.height, i.frame_number));
            }
            HostEffect::Commit(c) => {
                for s in &c.changed {
                    log.push(format!("commit {}: layer {} '{}' visible={} alpha={} task={}", c.commit_id, s.layer_id, s.name, s.visible, s.alpha, s.task_id));
                }
                let _ = self.tx.send(Job::Present(c.commit_id));
                for (l, b, _) in &c.latched {
                    // the previous buffer of this layer is released by the driver thread later
                    let _ = (l, b);
                }
            }
            HostEffect::LayerRemoved { layer_id } => log.push(format!("layer {layer_id} removed")),
            HostEffect::BufferEvicted { buffer_id } => log.push(format!("evict {buffer_id:#x}")),
            HostEffect::DisplayChanged(_) => log.push("display changed".into()),
            HostEffect::PowerMode { mode, .. } => log.push(format!("power mode {mode}")),
            HostEffect::SetVsyncEnabled(on) => log.push(format!("vsync enabled: {on}")),
        }
    }
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut secs = 60u64;
    let mut hz = 60u32;
    while !args.is_empty() && args[0] != "--" {
        match args[0].as_str() {
            "--secs" => {
                secs = args[1].parse().unwrap();
                args.drain(..2);
            }
            "--vsync-hz" => {
                hz = args[1].parse().unwrap();
                args.drain(..2);
            }
            o => panic!("unknown option {o}"),
        }
    }
    if !args.is_empty() {
        args.remove(0);
    }
    let bfs = std::env::var("RB_BINDERFS").expect("RB_BINDERFS (run through tools/vm/run.sh)");
    let dev = format!("{bfs}/binder");
    let sm_ps = ProcessState::open(&dev, 4).expect("open binder");
    sm_ps.become_context_manager(Arc::new(ServiceManagerShim(Arc::new(rbsm::ServiceManager::new())))).expect("context manager");
    sm_ps.start_thread_pool();
    let sf_ps = ProcessState::open(&dev, 8).expect("open binder (sf)");
    sf_ps.start_thread_pool();

    let log = Arc::new(Mutex::new(Vec::new()));
    let (tx, rx) = channel();
    let sf = SurfaceFlinger::new(ServerConfig::default(), Box::new(LogHost { log: log.clone(), tx }));
    let cm = sf_ps.context_manager();
    let probe = rbbinder::SpIBinder::new_local(rbbinder::FnService {
        descriptor: "rbsf.IProbe".into(),
        f: |_c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32| -> i32 { 0 },
    });
    for (name, b) in [(SERVICE_NAME_LEGACY, sf.legacy_service()), (SERVICE_NAME_AIDL, sf.aidl_service()), ("rbsf.probe", probe)] {
        let mut d = Parcel::new();
        d.write_interface_token("android.os.IServiceManager");
        d.write_str16(name);
        d.write_strong_binder(Some(&b));
        d.write_bool(false);
        d.write_i32(8);
        let mut r = cm.transact(rbsm::tx::ADD_SERVICE, &d, 0).expect("addService");
        Status::read_header(&mut r).expect("addService status");
    }
    eprintln!("smoke_server: registered {SERVICE_NAME_LEGACY} and {SERVICE_NAME_AIDL} on {dev}");

    let stop = Arc::new(AtomicBool::new(false));
    let driver = {
        let (sf, stop) = (sf.clone(), stop.clone());
        std::thread::spawn(move || {
            let period = 1_000_000_000i64 / hz as i64;
            while !stop.load(Ordering::SeqCst) {
                let t = monotonic_ns();
                sf.vsync(t, t, period);
                while let Ok(j) = rx.try_recv() {
                    match j {
                        Job::Present(c) => sf.frame_presented(c, monotonic_ns(), Fence::NO_FENCE),
                    }
                }
                // release whatever the core is waiting for (we do not read the buffers)
                let waiting: Vec<(LayerId, u64)> = sf.with_core(|c| {
                    (1..64).flat_map(|l| c.awaiting_ids(l).into_iter().map(move |b| (l, b))).collect()
                });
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
                eprintln!("smoke_server: timeout, killed the client");
                break 124;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    std::thread::sleep(Duration::from_millis(200));
    stop.store(true, Ordering::SeqCst);
    let _ = driver.join();
    let layers = sf.with_core(|c| c.layer_count());
    for l in log.lock().unwrap().iter() {
        eprintln!("[sf] {l}");
    }
    eprintln!("smoke_server: client exit code {code}, layers alive at the end: {layers}");
    std::process::exit(code);
}
