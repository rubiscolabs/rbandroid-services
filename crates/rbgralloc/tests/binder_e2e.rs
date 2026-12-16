//! The allocator service over the real kernel binder driver (run in the VM rig, `cargo test -p rbgralloc` does): a
//! servicemanager (`rbsm`), the service registered in it as `android.hardware.graphics.allocator.IAllocator/default`, and
//! a client in another binder process state that speaks the AIDL V2 wire exactly like libui's `Gralloc5.cpp`.

use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use rbbinder::status::*;
use rbbinder::{Parcel, ProcessState, SpIBinder, Status, binderfs};
use rbgralloc::alloc::Descriptor;
use rbgralloc::service::{self, CODE_ALLOCATE, CODE_ALLOCATE2, CODE_GET_HASH, CODE_GET_SUFFIX, CODE_GET_VERSION, CODE_IS_SUPPORTED};
use rbgralloc::shared::format::{hal, usage};
use rbgralloc::shared::handle::HandleV1;
use rbgralloc::wire;
use rbgralloc::{Allocator, AllocatorService, MemfdBacking};
use rbsm::ServiceManager;

static N: AtomicU32 = AtomicU32::new(0);

struct World {
    _sm: Arc<ProcessState>,
    _hal: Arc<ProcessState>,
    client: Arc<ProcessState>,
}

fn world() -> World {
    let m = binderfs::sandbox_mount().expect("RB_BINDERFS (run through the VM rig)");
    let n = N.fetch_add(1, Ordering::SeqCst);
    let dev = binderfs::create_device(&m, &format!("gralloc-{}-{n}", std::process::id())).unwrap();
    let sm = ProcessState::open(&dev, 4).unwrap();
    sm.become_context_manager(Arc::new(ServiceManager::new())).unwrap();
    sm.start_thread_pool();
    let hal = ProcessState::open(&dev, 8).unwrap();
    hal.start_thread_pool();
    let svc = AllocatorService::new(Arc::new(Allocator::new(MemfdBacking)));
    svc.register(&hal.context_manager()).expect("registered");
    let client = ProcessState::open(&dev, 4).unwrap();
    client.start_thread_pool();
    World { _sm: sm, _hal: hal, client }
}

fn get_service(cm: &SpIBinder, name: &str) -> Option<SpIBinder> {
    let mut d = Parcel::new();
    d.write_interface_token("android.os.IServiceManager");
    d.write_str16(name);
    let mut r = cm.transact(1, &d, 0).unwrap();
    Status::read_header(&mut r).unwrap();
    r.read_strong_binder().unwrap()
}

fn call(b: &SpIBinder, code: u32, f: impl FnOnce(&mut Parcel)) -> rbbinder::Result<Parcel> {
    let mut d = Parcel::new();
    d.write_interface_token(service::DESCRIPTOR);
    f(&mut d);
    let mut r = b.transact(code, &d, 0).map_err(Status::Transport)?;
    Status::read_header(&mut r)?;
    Ok(r)
}

fn desc(w: i32, h: i32, f: i32, u: u64) -> Descriptor {
    Descriptor { name: b"binder-test".to_vec(), width: w, height: h, layer_count: 1, format: f, usage: u, ..Default::default() }
}

fn allocate2(b: &SpIBinder, d: &Descriptor, count: i32) -> rbbinder::Result<(i32, Vec<(Vec<std::os::fd::OwnedFd>, Vec<i32>)>)> {
    let mut r = call(b, CODE_ALLOCATE2, |p| {
        wire::write_descriptor(p, d);
        p.write_i32(count);
    })?;
    wire::read_allocation_result(&mut r).map_err(Status::Transport)
}

fn svc(w: &World) -> SpIBinder {
    get_service(&w.client.context_manager(), service::SERVICE_NAME).expect("the allocator is registered")
}

#[test]
fn registered_under_the_name_libui_waits_for_with_its_descriptor() {
    let w = world();
    let b = svc(&w);
    assert_eq!(service::SERVICE_NAME, "android.hardware.graphics.allocator.IAllocator/default");
    assert!(b.ping());
    assert_eq!(b.interface_descriptor().unwrap(), "android.hardware.graphics.allocator.IAllocator");
    let cm = w.client.context_manager();
    assert!(get_service(&cm, "android.hardware.graphics.allocator.IAllocator/other").is_none());
}

#[test]
fn version_hash_and_suffix() {
    let w = world();
    let b = svc(&w);
    // getInterfaceVersion: what Gralloc5.cpp waitForAllocator() asks first (needs >= 2)
    let mut r = call(&b, CODE_GET_VERSION, |_| {}).unwrap();
    assert_eq!(r.read_i32().unwrap(), 2);
    let mut r = call(&b, CODE_GET_HASH, |_| {}).unwrap();
    assert_eq!(r.read_str16().unwrap(), "9499fec09c544e9de5be3c87125721600f8ade66");
    let mut r = call(&b, CODE_GET_SUFFIX, |_| {}).unwrap();
    assert_eq!(r.read_str16().unwrap(), "rubisco");
    assert_eq!((CODE_GET_VERSION, CODE_GET_HASH), (0x00ff_ffff, 0x00ff_fffe));
}

#[test]
fn allocate2_returns_fds_and_the_v1_handle_that_crossed_the_driver() {
    let w = world();
    let b = svc(&w);
    let (stride, bufs) = allocate2(&b, &desc(1080, 1920, hal::RGBA_8888, 0x933), 1).unwrap();
    assert_eq!(stride, 1088);
    assert_eq!(bufs.len(), 1);
    let (fds, ints) = &bufs[0];
    assert_eq!(fds.len(), 1);
    assert_eq!(ints.len(), 24);
    let h = HandleV1::from_ints(ints, 1).unwrap();
    assert_eq!(h.pixel_stride, 1088);
    assert_eq!(h.fourcc, u32::from_le_bytes(*b"AB24"));
    // the fd is a real shared mapping of the right size, written by us and seen through a second fd of the same buffer
    // SAFETY: mapping and unmapping an fd we own.
    unsafe {
        let len = h.meta_offset() as usize;
        let p = libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fds[0].as_raw_fd(), 0);
        assert_ne!(p, libc::MAP_FAILED);
        *(p as *mut u8).add(len - 1) = 0x42;
        let mut st: libc::stat = std::mem::zeroed();
        libc::fstat(fds[0].as_raw_fd(), &mut st);
        assert_eq!(st.st_size as usize, len + 4096);
        let p2 = libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_SHARED, libc::dup(fds[0].as_raw_fd()), 0);
        assert_eq!(*(p2 as *const u8).add(len - 1), 0x42);
        libc::munmap(p, len);
        libc::munmap(p2, len);
    }
}

#[test]
fn several_buffers_and_planes_cross_the_driver() {
    let w = world();
    let b = svc(&w);
    let (_, bufs) = allocate2(&b, &desc(640, 480, hal::YCBCR_420_888, usage::VIDEO_ENCODER), 3).unwrap();
    assert_eq!(bufs.len(), 3);
    let mut ids = std::collections::HashSet::new();
    for (fds, ints) in &bufs {
        assert_eq!(fds.len(), 2, "one dup per plane");
        ids.insert(HandleV1::from_ints(ints, 2).unwrap().id);
    }
    assert_eq!(ids.len(), 3);
}

#[test]
fn is_supported_answers() {
    let w = world();
    let b = svc(&w);
    let ask = |d: Descriptor| {
        let mut r = call(&b, CODE_IS_SUPPORTED, |p| wire::write_descriptor(p, &d)).unwrap();
        r.read_bool().unwrap()
    };
    assert!(ask(desc(100, 100, hal::RGBA_8888, 0x33)));
    assert!(ask(desc(100, 100, hal::IMPLEMENTATION_DEFINED, usage::GPU_TEXTURE)));
    assert!(!ask(desc(100, 100, hal::RGBA_8888, usage::PROTECTED)));
    assert!(!ask(desc(100, 100, hal::RAW_OPAQUE, 0)));
    assert!(!ask(desc(0, 100, hal::RGBA_8888, 0)));
    assert!(!ask(desc(100, 100, hal::RGBA_8888, 1 << 40)));
}

#[test]
fn errors_are_service_specific_allocation_errors() {
    let w = world();
    let b = svc(&w);
    let e = allocate2(&b, &desc(0, 100, hal::RGBA_8888, 0), 1).err().unwrap();
    assert!(matches!(e, Status::ServiceSpecific { code: 0, .. }), "BAD_DESCRIPTOR: {e:?}");
    let e = allocate2(&b, &desc(100, 100, hal::RGBA_8888, usage::PROTECTED), 1).err().unwrap();
    assert!(matches!(e, Status::ServiceSpecific { code: 2, .. }), "UNSUPPORTED: {e:?}");
    let e = allocate2(&b, &desc(100, 100, hal::RGBA_8888, 0), 0).err().unwrap();
    assert!(matches!(e, Status::ServiceSpecific { code: 0, .. }), "count 0: {e:?}");
    let e = allocate2(&b, &desc(100, 100, hal::RGBA_8888, 0), 1000).err().unwrap();
    assert!(matches!(e, Status::ServiceSpecific { code: 0, .. }), "count too large: {e:?}");
    // the deprecated allocate(byte[]) is HIDL mapper 4 only
    let e = call(&b, CODE_ALLOCATE, |p| {
        p.write_byte_array(Some(&[1, 2, 3]));
        p.write_i32(1);
    })
    .err()
    .unwrap();
    assert!(matches!(e, Status::ServiceSpecific { code: 2, .. }), "{e:?}");
    // a request for another interface, an unknown code and a truncated parcel are transport errors, not crashes
    let mut d = Parcel::new();
    d.write_interface_token("not.the.interface");
    assert_eq!(b.transact(CODE_GET_SUFFIX, &d, 0).err(), Some(BAD_TYPE));
    let mut d = Parcel::new();
    d.write_interface_token(service::DESCRIPTOR);
    assert_eq!(b.transact(77, &d, 0).err(), Some(UNKNOWN_TRANSACTION));
    let mut d = Parcel::new();
    d.write_interface_token(service::DESCRIPTOR);
    d.write_i32(1);
    d.write_i32(9999);
    assert!(b.transact(CODE_ALLOCATE2, &d, 0).is_err());
    // the service is still alive and serving
    assert!(allocate2(&b, &desc(16, 16, hal::RGBA_8888, 0), 1).is_ok());
}

/// Full stack when the host mapper is available: the buffer comes through binder, the stable-C library imports and maps it.
#[test]
fn allocator_over_binder_then_the_mapper_library() {
    let Ok(path) = std::env::var("RB_MAPPER_SO") else {
        eprintln!("binder_e2e: RB_MAPPER_SO not set (SKIPPED the mapper half)");
        return;
    };
    let w = world();
    let b = svc(&w);
    let (stride, bufs) = allocate2(&b, &desc(256, 64, hal::RGBA_8888, 0x33), 1).unwrap();
    let (fds, ints) = &bufs[0];
    // SAFETY: the C ABI of IMapper.h, driven by hand (the layout is checked in mapper_abi.rs and check-abi.sh).
    unsafe {
        let c = std::ffi::CString::new(path).unwrap();
        let so = libc::dlopen(c.as_ptr(), libc::RTLD_NOW);
        assert!(!so.is_null());
        let load: unsafe extern "C" fn(*mut *const u8) -> i32 = std::mem::transmute(libc::dlsym(so, c"AIMapper_loadIMapper".as_ptr()));
        let mut m: *const u8 = std::ptr::null();
        assert_eq!(load(&mut m), 0);
        let slot = |i: usize| *(m.add(8 + 8 * i) as *const usize);
        type Import = unsafe extern "C" fn(*const i32, *mut *const i32) -> i32;
        type Lock = unsafe extern "C" fn(*const i32, u64, [i32; 4], i32, *mut *mut u8) -> i32;
        type Unlock = unsafe extern "C" fn(*const i32, *mut i32) -> i32;
        type Free = unsafe extern "C" fn(*const i32) -> i32;
        let import: Import = std::mem::transmute(slot(0));
        let free: Free = std::mem::transmute(slot(1));
        let lock: Lock = std::mem::transmute(slot(3));
        let unlock: Unlock = std::mem::transmute(slot(4));
        // raw handle = what Gralloc5 builds from the AIDL NativeHandle
        let mut raw: Vec<i32> = vec![12, 1, 24, libc::dup(fds[0].as_raw_fd())];
        raw.extend(ints);
        let mut h: *const i32 = std::ptr::null();
        assert_eq!(import(raw.as_ptr(), &mut h), 0);
        let mut p: *mut u8 = std::ptr::null_mut();
        assert_eq!(lock(h, 0x33, [0; 4], -1, &mut p), 0);
        assert_eq!(stride, 256);
        for i in 0..(256 * 4 * 64) {
            *p.add(i) = (i % 251) as u8;
        }
        let mut f = 0;
        assert_eq!(unlock(h, &mut f), 0);
        assert_eq!(free(h), 0);
        libc::close(raw[3]);
        // read the pixels back through a plain mapping of the fd the service gave us
        let q = libc::mmap(std::ptr::null_mut(), 256 * 4 * 64, libc::PROT_READ, libc::MAP_SHARED, fds[0].as_raw_fd(), 0) as *const u8;
        assert_eq!(*q.add(1000), (1000 % 251) as u8);
        libc::munmap(q as *mut _, 256 * 4 * 64);
    }
}
