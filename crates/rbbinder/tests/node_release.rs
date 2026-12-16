//! A node's owner must hear about the last reference going away (BR_RELEASE / BR_DECREFS) promptly,
//! without the dropping process making any further call (SurfaceFlinger frees a layer when its
//! handle binder dies; libbinder's `BBinder::onLastStrongRef`).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rbbinder::status::*;
use rbbinder::*;

static DEV_N: AtomicU32 = AtomicU32::new(0);

fn device() -> PathBuf {
    let m = binderfs::sandbox_mount().expect("RB_BINDERFS not set: run through the VM runner");
    let name = format!("nr{}-{}", std::process::id(), DEV_N.fetch_add(1, Ordering::Relaxed));
    binderfs::create_device(&m, &name).expect("create binder device")
}

struct Held(Arc<AtomicBool>);
impl Remotable for Held {
    fn descriptor(&self) -> String {
        "test.IHeld".into()
    }
    fn on_transact(&self, _c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32) -> StatusT {
        OK
    }
}
impl Drop for Held {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn wait_flag(flag: &AtomicBool, ms: u64) -> bool {
    let t = Instant::now();
    while t.elapsed() < Duration::from_millis(ms) {
        if flag.load(Ordering::SeqCst) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    flag.load(Ordering::SeqCst)
}

/// The server's `getObject` service hands out a fresh `Held` per call (`threads` looper threads).
fn rig(threads: u32) -> (Arc<ProcessState>, Arc<ProcessState>, SpIBinder, Arc<AtomicBool>) {
    let dev = device();
    let server = ProcessState::open(&dev, threads).unwrap();
    let flag = Arc::new(AtomicBool::new(false));
    let f2 = flag.clone();
    let sm = FnService {
        descriptor: "test.IStore".into(),
        f: move |_c: u32, _d: &mut Parcel, r: &mut Parcel, _f: u32| -> StatusT {
            r.write_no_exception();
            r.write_strong_binder(Some(&SpIBinder::new_local(Held(f2.clone()))));
            OK
        },
    };
    server.become_context_manager(Arc::new(sm)).unwrap();
    server.start_thread_pool();
    let client = ProcessState::open(&dev, 2).unwrap();
    client.start_thread_pool();
    let cm = client.context_manager();
    (server, client, cm, flag)
}

fn get_object(cm: &SpIBinder) -> SpIBinder {
    let mut d = Parcel::new();
    d.write_interface_token("test.IStore");
    let mut r = cm.transact(1, &d, 0).unwrap();
    Status::read_header(&mut r).unwrap();
    r.read_strong_binder().unwrap().unwrap()
}

#[test]
fn dropping_the_last_proxy_frees_the_object_without_further_calls() {
    let (_s, _c, cm, flag) = rig(4);
    let b = get_object(&cm);
    assert!(b.ping());
    assert!(!flag.load(Ordering::SeqCst));
    drop(b);
    // no calls from here on
    assert!(wait_flag(&flag, 500), "the owner never saw the last reference go");
}

#[test]
fn dropping_without_ever_calling_the_object() {
    let (_s, _c, cm, flag) = rig(4);
    drop(get_object(&cm));
    assert!(wait_flag(&flag, 500), "the owner never saw the last reference go (object never called)");
}

#[test]
fn dropping_from_a_secondary_thread() {
    let (_s, _c, cm, flag) = rig(4);
    let b = get_object(&cm);
    std::thread::spawn(move || drop(b)).join().unwrap();
    assert!(wait_flag(&flag, 500), "the owner never saw the last reference go (dropped on another thread)");
}

#[test]
fn single_looper_thread_owner() {
    let (_s, _c, cm, flag) = rig(1);
    let b = get_object(&cm);
    drop(b);
    assert!(wait_flag(&flag, 500), "single threaded owner");
}

struct Counted(Arc<AtomicU32>);
impl Remotable for Counted {
    fn descriptor(&self) -> String {
        "test.ICounted".into()
    }
    fn on_transact(&self, _c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32) -> StatusT {
        OK
    }
}
impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn many_objects_all_freed() {
    let dev = device();
    let server = ProcessState::open(&dev, 4).unwrap();
    let freed = Arc::new(AtomicU32::new(0));
    let f2 = freed.clone();
    server
        .become_context_manager(Arc::new(FnService {
            descriptor: "test.IStore".into(),
            f: move |_c: u32, _d: &mut Parcel, r: &mut Parcel, _f: u32| -> StatusT {
                r.write_no_exception();
                r.write_strong_binder(Some(&SpIBinder::new_local(Counted(f2.clone()))));
                OK
            },
        }))
        .unwrap();
    server.start_thread_pool();
    let client = ProcessState::open(&dev, 2).unwrap();
    client.start_thread_pool();
    let cm = client.context_manager();
    // some are used, some are not, some are held in a vector then dropped together
    let objs: Vec<SpIBinder> = (0..50).map(|_| get_object(&cm)).collect();
    for (i, o) in objs.iter().enumerate() {
        if i % 2 == 0 {
            assert!(o.ping());
        }
    }
    drop(objs);
    let t = Instant::now();
    while freed.load(Ordering::SeqCst) < 50 && t.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(freed.load(Ordering::SeqCst), 50);
}

/// Role of the child in `child_process_drops_the_last_reference`.
#[test]
fn role_node_dropper() {
    let Ok(dev) = std::env::var("RB_TEST_DROPPER_DEVICE") else { return };
    let ps = ProcessState::open(&dev, 2).unwrap();
    ps.start_thread_pool();
    let cm = ps.context_manager();
    let b = get_object(&cm);
    assert!(b.ping());
    drop(b);
    // the child lingers without calling anything: the release must not depend on it
    std::thread::sleep(Duration::from_millis(1500));
    std::process::exit(0);
}

#[test]
fn child_process_drops_the_last_reference() {
    let dev = device();
    let server = ProcessState::open(&dev, 4).unwrap();
    let flag = Arc::new(AtomicBool::new(false));
    let f2 = flag.clone();
    server
        .become_context_manager(Arc::new(FnService {
            descriptor: "test.IStore".into(),
            f: move |_c: u32, _d: &mut Parcel, r: &mut Parcel, _f: u32| -> StatusT {
                r.write_no_exception();
                r.write_strong_binder(Some(&SpIBinder::new_local(Held(f2.clone()))));
                OK
            },
        }))
        .unwrap();
    server.start_thread_pool();
    let exe = std::env::current_exe().unwrap();
    let mut child = std::process::Command::new(exe)
        .args(["--exact", "role_node_dropper", "--nocapture", "--test-threads=1"])
        .env("RB_TEST_DROPPER_DEVICE", &dev)
        .spawn()
        .unwrap();
    assert!(wait_flag(&flag, 1200), "the owner never saw the child's last reference go while the child idles");
    child.wait().unwrap();
}
