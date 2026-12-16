//! The AIMapper stable-C library (`mapper/`, built for the host: `tools/android/gralloc/build-mapper.sh host`) exercised
//! through its C ABI exactly like libui's `Gralloc5.cpp` does: `dlopen` + `AIMapper_loadIMapper`, then every function
//! of `AIMapperV5` on real buffers produced by the allocator (`rbgralloc::Allocator`, memfd backing).
//!
//! The ABI structs are re-declared here from `IMapper.h`, independently of the library. Needs the library path in
//! `RB_MAPPER_SO` (and `RBVM_ADD` of the same path so that the VM rig copies it into the guest):
//! `tools/android/gralloc/test.sh` does both. Without `RB_MAPPER_SO` the tests are skipped with a note.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::os::fd::{AsRawFd, IntoRawFd};
use std::sync::OnceLock;

use rbgralloc::alloc::{Buffer, Descriptor};
use rbgralloc::backing::MemfdBacking;
use rbgralloc::shared::format::{self, hal, usage};
use rbgralloc::Allocator;

// ---- IMapper.h, by hand ----------------------------------------------------------------------------------------------

#[repr(C)]
struct NativeHandle {
    version: c_int,
    num_fds: c_int,
    num_ints: c_int,
    data: [c_int; 0],
}
type BufferHandle = *const NativeHandle;
#[repr(C)]
#[derive(Clone, Copy)]
struct ARect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct MetadataType {
    name: *const c_char,
    value: i64,
}
#[repr(C)]
struct MetadataTypeDescription {
    metadata_type: MetadataType,
    description: *const c_char,
    is_gettable: bool,
    is_settable: bool,
    reserved: [u8; 32],
}
type DumpCb = unsafe extern "C" fn(*mut c_void, MetadataType, *const c_void, usize);
type BeginCb = unsafe extern "C" fn(*mut c_void);

#[repr(C)]
struct V5 {
    import_buffer: unsafe extern "C" fn(*const NativeHandle, *mut BufferHandle) -> i32,
    free_buffer: unsafe extern "C" fn(BufferHandle) -> i32,
    get_transport_size: unsafe extern "C" fn(BufferHandle, *mut u32, *mut u32) -> i32,
    lock: unsafe extern "C" fn(BufferHandle, u64, ARect, c_int, *mut *mut c_void) -> i32,
    unlock: unsafe extern "C" fn(BufferHandle, *mut c_int) -> i32,
    flush: unsafe extern "C" fn(BufferHandle) -> i32,
    reread: unsafe extern "C" fn(BufferHandle) -> i32,
    get_metadata: unsafe extern "C" fn(BufferHandle, MetadataType, *mut c_void, usize) -> i32,
    get_standard: unsafe extern "C" fn(BufferHandle, i64, *mut c_void, usize) -> i32,
    set_metadata: unsafe extern "C" fn(BufferHandle, MetadataType, *const c_void, usize) -> i32,
    set_standard: unsafe extern "C" fn(BufferHandle, i64, *const c_void, usize) -> i32,
    list: unsafe extern "C" fn(*mut *const MetadataTypeDescription, *mut usize) -> i32,
    dump_buffer: unsafe extern "C" fn(BufferHandle, DumpCb, *mut c_void) -> i32,
    dump_all: unsafe extern "C" fn(BeginCb, DumpCb, *mut c_void) -> i32,
    reserved: unsafe extern "C" fn(BufferHandle, *mut *mut c_void, *mut u64) -> i32,
}
#[repr(C, align(16))]
struct AIMapper {
    version: u32,
    v5: V5,
}

const NONE: i32 = 0;
const BAD_BUFFER: i32 = 2;
const BAD_VALUE: i32 = 3;
const UNSUPPORTED: i32 = 7;
const STD: &str = "android.hardware.graphics.common.StandardMetadataType";

struct Mapper(&'static AIMapper);
// SAFETY: the library's functions are thread safe (a global lock); the table is immutable.
unsafe impl Send for Mapper {}
unsafe impl Sync for Mapper {}

fn mapper() -> Option<&'static Mapper> {
    static M: OnceLock<Option<Mapper>> = OnceLock::new();
    M.get_or_init(|| {
        let Ok(path) = std::env::var("RB_MAPPER_SO") else {
            eprintln!("mapper_abi: RB_MAPPER_SO not set: tools/android/gralloc/test.sh builds the host mapper and sets it (SKIPPED)");
            return None;
        };
        let c = CString::new(path.clone()).unwrap();
        // SAFETY: dlopen/dlsym with valid strings; the result is checked.
        unsafe {
            let so = libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            assert!(!so.is_null(), "dlopen {path}: {}", CStr::from_ptr(libc::dlerror()).to_string_lossy());
            let f = libc::dlsym(so, c"AIMapper_loadIMapper".as_ptr());
            assert!(!f.is_null(), "no AIMapper_loadIMapper");
            let load: unsafe extern "C" fn(*mut *const AIMapper) -> i32 = std::mem::transmute(f);
            let mut p: *const AIMapper = std::ptr::null();
            assert_eq!(load(&mut p), NONE);
            assert!(!p.is_null());
            Some(Mapper(&*p))
        }
    })
    .as_ref()
}

macro_rules! need_mapper {
    () => {
        match mapper() {
            Some(m) => &m.0.v5,
            None => return,
        }
    };
}

fn std_type(v: i64) -> MetadataType {
    static NAME: &CStr = c"android.hardware.graphics.common.StandardMetadataType";
    MetadataType { name: NAME.as_ptr(), value: v }
}

fn desc(w: i32, h: i32, f: i32, u: u64) -> Descriptor {
    Descriptor { name: b"abi-test".to_vec(), width: w, height: h, layer_count: 1, format: f, usage: u, ..Default::default() }
}

/// A raw `native_handle_t` (malloc'd) from an allocation, like libui's `makeFromAidl`.
fn raw_handle(b: &Buffer) -> *mut NativeHandle {
    // SAFETY: a malloc'd block with the layout of native_handle_t + fds + ints.
    unsafe {
        let n = b.fds.len();
        let blk = libc::malloc(12 + 4 * (n + 24)) as *mut NativeHandle;
        (*blk).version = 12;
        (*blk).num_fds = n as c_int;
        (*blk).num_ints = 24;
        let d = (blk as *mut c_int).add(3);
        for (i, fd) in b.fds.iter().enumerate() {
            *d.add(i) = libc::dup(fd.as_raw_fd());
        }
        for (i, v) in b.ints.iter().enumerate() {
            *d.add(n + i) = *v;
        }
        blk
    }
}

unsafe fn free_raw(h: *mut NativeHandle) {
    // SAFETY: closes the fds of a handle made by `raw_handle` and frees it.
    unsafe {
        for i in 0..(*h).num_fds as usize {
            libc::close(*(h as *const c_int).add(3 + i));
        }
        libc::free(h as *mut c_void);
    }
}

fn import(m: &V5, b: &Buffer) -> BufferHandle {
    let raw = raw_handle(b);
    let mut out: BufferHandle = std::ptr::null();
    // SAFETY: valid raw handle and out pointer.
    let e = unsafe { (m.import_buffer)(raw, &mut out) };
    assert_eq!(e, NONE, "importBuffer");
    // SAFETY: importBuffer dups what it keeps.
    unsafe { free_raw(raw) };
    out
}

/// What `Gralloc5.cpp getStandardMetadata<T>` does: a 128 byte buffer, then again with the size asked for.
fn get(m: &V5, h: BufferHandle, t: i64) -> Vec<u8> {
    let mut buf = vec![0u8; 128];
    // SAFETY: valid buffer.
    let mut n = unsafe { (m.get_standard)(h, t, buf.as_mut_ptr() as *mut c_void, buf.len()) };
    assert!(n >= 0, "getStandardMetadata({t}) = {n}");
    if n as usize > buf.len() {
        buf.resize(n as usize, 0);
        // SAFETY: valid buffer.
        n = unsafe { (m.get_standard)(h, t, buf.as_mut_ptr() as *mut c_void, buf.len()) };
        assert!(n >= 0 && n as usize <= buf.len());
    }
    buf.truncate(n as usize);
    buf
}

/// Independent decoder of the stable-C encoding (the MetadataReader of IMapperMetadataTypes.h).
struct Rd<'a>(&'a [u8]);
impl<'a> Rd<'a> {
    fn n(&mut self, n: usize) -> &'a [u8] {
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        a
    }
    fn i64(&mut self) -> i64 {
        i64::from_le_bytes(self.n(8).try_into().unwrap())
    }
    fn i32(&mut self) -> i32 {
        i32::from_le_bytes(self.n(4).try_into().unwrap())
    }
    fn s(&mut self) -> String {
        let l = self.i64() as usize;
        String::from_utf8(self.n(l).to_vec()).unwrap()
    }
    fn header(&mut self, t: i64) {
        assert_eq!(self.s(), STD);
        assert_eq!(self.i64(), t);
    }
}

fn u64_of(m: &V5, h: BufferHandle, t: i64) -> u64 {
    let b = get(m, h, t);
    let mut r = Rd(&b);
    r.header(t);
    r.i64() as u64
}

#[derive(Debug, PartialEq)]
struct PlaneL {
    comps: Vec<(i64, i64, i64)>,
    offset: i64,
    incr: i64,
    stride: i64,
    w: i64,
    h: i64,
    size: i64,
    hs: i64,
    vs: i64,
}

fn planes_of(m: &V5, h: BufferHandle) -> Vec<PlaneL> {
    let b = get(m, h, 15);
    let mut r = Rd(&b);
    r.header(15);
    let n = r.i64();
    (0..n)
        .map(|_| {
            let nc = r.i64();
            let comps = (0..nc)
                .map(|_| {
                    assert_eq!(r.s(), "android.hardware.graphics.common.PlaneLayoutComponentType");
                    let t = r.i64();
                    (t, r.i64(), r.i64())
                })
                .collect();
            PlaneL { comps, offset: r.i64(), incr: r.i64(), stride: r.i64(), w: r.i64(), h: r.i64(), size: r.i64(), hs: r.i64(), vs: r.i64() }
        })
        .collect()
}

fn whole() -> ARect {
    ARect { left: 0, top: 0, right: 0, bottom: 0 }
}

const RW: u64 = 0x33; // CPU_READ_OFTEN | CPU_WRITE_OFTEN

// ---- tests --------------------------------------------------------------------------------------------------------------

#[test]
fn the_table_has_version_5_and_every_function() {
    let Some(m) = mapper() else { return };
    assert_eq!(m.0.version, 5);
    // the struct is 8 + 15 pointers; each slot must be a real code address
    let base = m.0 as *const AIMapper as *const usize;
    // SAFETY: reading the pointers of the table by position, as C would (v5 starts at byte 8).
    unsafe {
        for i in 0..15 {
            let p = *base.add(1 + i);
            assert!(p != 0, "slot {i}");
        }
    }
    // `alignas(16)` on the member `version` does not pad it: v5 follows at 8 (checked against the real header by tools/android/gralloc/check-abi.sh)
    assert_eq!(std::mem::offset_of!(AIMapper, v5), 8);
    assert_eq!(std::mem::align_of::<AIMapper>(), 16);
}

#[test]
fn import_metadata_lock_roundtrip_rgba() {
    let m = need_mapper!();
    let a = Allocator::new(MemfdBacking);
    let b = a.allocate(&desc(100, 10, hal::RGBA_8888, 0x1_0000_0933)).unwrap();
    let h = import(m, &b);
    // SAFETY: valid imported handle; all out pointers are ours.
    unsafe {
        let (mut nf, mut ni) = (0u32, 0u32);
        assert_eq!((m.get_transport_size)(h, &mut nf, &mut ni), NONE);
        assert_eq!((nf, ni), (1, 24), "only the v1 contract travels");
        assert_eq!((*h).num_ints, 28, "the imported handle carries 4 local ints after the contract");
        // metadata, decoded independently
        assert_eq!(u64_of(m, h, 3), 100);
        assert_eq!(u64_of(m, h, 4), 10);
        assert_eq!(u64_of(m, h, 5), 1);
        assert_eq!(u64_of(m, h, 9), 0x1_0000_0933);
        assert_eq!(u64_of(m, h, 11), 0);
        assert_eq!(u64_of(m, h, 8), 0, "linear modifier");
        let id = u64_of(m, h, 1);
        assert_eq!(id, b.ints[22] as u32 as u64 | (b.ints[23] as u32 as u64) << 32);
        let nm = get(m, h, 2);
        let mut r = Rd(&nm);
        r.header(2);
        assert_eq!(r.s(), "abi-test");
        let fmt = get(m, h, 6);
        let mut r = Rd(&fmt);
        r.header(6);
        assert_eq!(r.i32(), hal::RGBA_8888);
        let fcc = get(m, h, 7);
        let mut r = Rd(&fcc);
        r.header(7);
        assert_eq!(r.i32() as u32, u32::from_le_bytes(*b"AB24"));
        let st = get(m, h, 23);
        let mut r = Rd(&st);
        r.header(23);
        assert_eq!(r.i32(), 112, "STRIDE in pixels == AllocationResult.stride");
        assert_eq!(b.stride, 112);
        let planes = planes_of(m, h);
        assert_eq!(planes.len(), 1);
        assert_eq!(planes[0].comps, vec![(1 << 10, 0, 8), (1 << 11, 8, 8), (1 << 12, 16, 8), (1 << 30, 24, 8)]);
        assert_eq!((planes[0].stride, planes[0].w, planes[0].h, planes[0].size, planes[0].incr), (448, 100, 10, 4480, 32));
        let alloc = u64_of(m, h, 10);
        assert_eq!(alloc, 8192 + 4096, "pixels (4480 bytes padded to two pages) + one metadata page");
        // lock, write, unlock, lock, read
        let mut p: *mut c_void = std::ptr::null_mut();
        assert_eq!((m.lock)(h, RW, whole(), -1, &mut p), NONE);
        assert!(!p.is_null());
        for y in 0..10usize {
            for x in 0..100usize {
                let px = (p as *mut u8).add(y * 448 + x * 4) as *mut u32;
                *px = 0xff00_0000 | (y as u32) << 8 | x as u32;
            }
        }
        let mut fence = 0;
        assert_eq!((m.unlock)(h, &mut fence), NONE);
        assert_eq!(fence, -1);
        // another import of the same raw buffer (another process, in effect) sees the same pixels
        let h2 = import(m, &b);
        assert_ne!(h, h2);
        let mut p2: *mut c_void = std::ptr::null_mut();
        assert_eq!((m.lock)(h2, 0x3, ARect { left: 10, top: 2, right: 50, bottom: 8 }, -1, &mut p2), NONE);
        assert_eq!(*((p2 as *const u8).add(3 * 448 + 7 * 4) as *const u32), 0xff00_0000 | 3 << 8 | 7);
        assert_eq!((m.unlock)(h2, &mut fence), NONE);
        assert_eq!((m.free_buffer)(h2), NONE);
        assert_eq!((m.free_buffer)(h), NONE);
        assert_eq!((m.free_buffer)(h), BAD_BUFFER, "double free");
    }
}

#[test]
fn set_metadata_is_global_across_imports() {
    let m = need_mapper!();
    let a = Allocator::new(MemfdBacking);
    let b = a.allocate(&desc(64, 64, hal::RGBA_8888, usage::GPU_TEXTURE)).unwrap();
    let h1 = import(m, &b);
    let h2 = import(m, &b);
    // SAFETY: valid handles and buffers.
    unsafe {
        let ds = rbgralloc::golden::get("DATASPACE_DISPLAY_P3");
        assert_eq!((m.set_standard)(h1, 17, ds.as_ptr() as *const c_void, ds.len()), NONE);
        let got = get(m, h2, 17);
        assert_eq!(got, ds, "setStandardMetadata in one import is visible in the other");
        // through the generic entry points with the standard name
        let bm = rbgralloc::golden::get("BLEND_PREMULT");
        assert_eq!((m.set_metadata)(h2, std_type(18), bm.as_ptr() as *const c_void, bm.len()), NONE);
        let mut buf = [0u8; 128];
        let n = (m.get_metadata)(h1, std_type(18), buf.as_mut_ptr() as *mut c_void, buf.len());
        assert_eq!(&buf[..n as usize], &bm[..]);
        // unset HDR metadata is an empty stream
        assert_eq!((m.get_standard)(h1, 19, std::ptr::null_mut(), 0), 0);
        assert_eq!((m.get_standard)(h1, 20, std::ptr::null_mut(), 0), 0);
        // constant / read-only / unknown types
        let w = get(m, h1, 3);
        assert_eq!((m.set_standard)(h1, 3, w.as_ptr() as *const c_void, w.len()), BAD_VALUE);
        assert_eq!((m.set_standard)(h1, 7, w.as_ptr() as *const c_void, w.len()), UNSUPPORTED);
        assert_eq!((m.set_standard)(h1, 99, w.as_ptr() as *const c_void, w.len()), UNSUPPORTED);
        assert_eq!((m.get_standard)(h1, 99, std::ptr::null_mut(), 0), -UNSUPPORTED);
        assert_eq!((m.get_standard)(h1, 0, std::ptr::null_mut(), 0), -UNSUPPORTED);
        let vendor = MetadataType { name: c"vendor.acme.Meta".as_ptr(), value: 1 };
        assert_eq!((m.get_metadata)(h1, vendor, std::ptr::null_mut(), 0), -UNSUPPORTED);
        assert_eq!((m.set_metadata)(h1, vendor, w.as_ptr() as *const c_void, w.len()), UNSUPPORTED);
        let null_name = MetadataType { name: std::ptr::null(), value: 1 };
        assert_eq!((m.get_metadata)(h1, null_name, std::ptr::null_mut(), 0), -UNSUPPORTED);
        // malformed set
        assert_eq!((m.set_standard)(h1, 17, ds.as_ptr() as *const c_void, ds.len() - 1), BAD_VALUE);
        assert_eq!((m.free_buffer)(h1), NONE);
        assert_eq!((m.free_buffer)(h2), NONE);
        assert_eq!((m.get_standard)(h1, 3, std::ptr::null_mut(), 0), -BAD_BUFFER, "metadata of a freed buffer");
    }
}

#[test]
fn nv12_plane_layouts_give_libui_its_ycbcr_pointers() {
    let m = need_mapper!();
    let a = Allocator::new(MemfdBacking);
    let b = a.allocate(&desc(640, 480, hal::YCBCR_420_888, usage::VIDEO_ENCODER | 0x30)).unwrap();
    assert_eq!(b.fds.len(), 2);
    let h = import(m, &b);
    // SAFETY: valid handle and pointers.
    unsafe {
        let (mut nf, mut ni) = (0, 0);
        (m.get_transport_size)(h, &mut nf, &mut ni);
        assert_eq!((nf, ni), (2, 24));
        let pl = planes_of(m, h);
        assert_eq!(pl.len(), 2);
        let mut base: *mut c_void = std::ptr::null_mut();
        assert_eq!((m.lock)(h, RW, whole(), -1, &mut base), NONE);
        // Gralloc5Mapper::lock(android_ycbcr*): the code of libui, in Rust
        let (mut y, mut cb, mut cr, mut ystride, mut cstride, mut step) = (0usize, 0usize, 0usize, 0, 0, 0);
        for p in &pl {
            for c in &p.comps {
                let at = base as usize + p.offset as usize + (c.1 / 8) as usize;
                match c.0 {
                    1 => {
                        y = at;
                        ystride = p.stride;
                    }
                    2 => {
                        cb = at;
                        cstride = p.stride;
                        step = p.incr / 8;
                    }
                    4 => {
                        cr = at;
                    }
                    _ => {}
                }
            }
        }
        assert_eq!((y - base as usize, ystride), (0, 640));
        assert_eq!((cb - base as usize, cr - base as usize), (640 * 480, 640 * 480 + 1));
        assert_eq!((cstride, step), (640, 2));
        // write Y and chroma through those pointers and read back through a second import
        *(y as *mut u8) = 0x11;
        *(cb as *mut u8) = 0x22;
        *(cr as *mut u8) = 0x33;
        let mut f = 0;
        assert_eq!((m.unlock)(h, &mut f), NONE);
        let h2 = import(m, &b);
        let mut base2: *mut c_void = std::ptr::null_mut();
        assert_eq!((m.lock)(h2, 0x3, whole(), -1, &mut base2), NONE);
        assert_eq!(*(base2 as *const u8), 0x11);
        assert_eq!(*(base2 as *const u8).add(640 * 480), 0x22);
        assert_eq!(*(base2 as *const u8).add(640 * 480 + 1), 0x33);
        (m.unlock)(h2, &mut f);
        (m.free_buffer)(h2);
        (m.free_buffer)(h);
    }
}

#[test]
fn lock_and_unlock_refusals() {
    let m = need_mapper!();
    let a = Allocator::new(MemfdBacking);
    let b = a.allocate(&desc(32, 16, hal::RGB_565, 0x33)).unwrap();
    let h = import(m, &b);
    // SAFETY: valid handle and pointers.
    unsafe {
        let mut p: *mut c_void = std::ptr::null_mut();
        assert_eq!((m.lock)(h, 0, whole(), -1, &mut p), BAD_VALUE, "no cpu usage");
        assert_eq!((m.lock)(h, 1 << 8, whole(), -1, &mut p), BAD_VALUE, "a non-CPU usage bit");
        assert_eq!((m.lock)(h, 0x33 | 1 << 8, whole(), -1, &mut p), BAD_VALUE);
        assert_eq!((m.lock)(h, RW, ARect { left: 0, top: 0, right: 33, bottom: 16 }, -1, &mut p), BAD_VALUE, "past the width");
        assert_eq!((m.lock)(h, RW, ARect { left: -1, top: 0, right: 5, bottom: 5 }, -1, &mut p), BAD_VALUE);
        assert_eq!((m.lock)(h, RW, ARect { left: 5, top: 0, right: 3, bottom: 5 }, -1, &mut p), BAD_VALUE);
        let mut f = 0;
        assert_eq!((m.unlock)(h, &mut f), BAD_BUFFER, "not locked");
        assert_eq!((m.flush)(h), BAD_BUFFER);
        assert_eq!((m.reread)(h), BAD_BUFFER);
        // nested locks
        assert_eq!((m.lock)(h, RW, whole(), -1, &mut p), NONE);
        let mut p2: *mut c_void = std::ptr::null_mut();
        assert_eq!((m.lock)(h, 0x3, whole(), -1, &mut p2), NONE);
        assert_eq!(p, p2);
        assert_eq!((m.flush)(h), NONE);
        assert_eq!((m.reread)(h), NONE);
        assert_eq!((m.unlock)(h, &mut f), NONE);
        assert_eq!((m.unlock)(h, &mut f), NONE);
        assert_eq!((m.unlock)(h, &mut f), BAD_BUFFER);
        // an acquire fence is waited for and closed
        let mut pipe = [0; 2];
        assert_eq!(libc::pipe(pipe.as_mut_ptr()), 0);
        libc::write(pipe[1], b"x".as_ptr() as *const c_void, 1); // readable = "signaled"
        let mut before: libc::stat = std::mem::zeroed();
        libc::fstat(pipe[0], &mut before);
        assert_eq!((m.lock)(h, RW, whole(), pipe[0], &mut p), NONE);
        // closed by lock() (another test thread may already have reused the number: then it is another file)
        let mut after: libc::stat = std::mem::zeroed();
        assert!(libc::fstat(pipe[0], &mut after) != 0 || after.st_ino != before.st_ino, "the fence was closed by lock()");
        libc::close(pipe[1]);
        assert_eq!((m.unlock)(h, &mut f), NONE);
        // a null handle / garbage handle
        assert_eq!((m.lock)(std::ptr::null(), RW, whole(), -1, &mut p), BAD_BUFFER);
        assert_eq!((m.free_buffer)(std::ptr::null()), BAD_BUFFER);
        let junk = raw_handle(&b);
        assert_eq!((m.lock)(junk, RW, whole(), -1, &mut p), BAD_BUFFER, "a raw (never imported) handle is not an imported buffer");
        assert_eq!((m.free_buffer)(junk), BAD_BUFFER);
        free_raw(junk);
        (m.free_buffer)(h);
    }
}

#[test]
fn hostile_raw_handles_are_refused_not_crashed_on() {
    let m = need_mapper!();
    let a = Allocator::new(MemfdBacking);
    let b = a.allocate(&desc(64, 8, hal::RGBA_8888, 0x33)).unwrap();
    let mut out: BufferHandle = std::ptr::null();
    // SAFETY: handles are built by raw_handle; mutated copies stay well formed C structures.
    unsafe {
        assert_eq!((m.import_buffer)(std::ptr::null(), &mut out), BAD_BUFFER);
        let raw = raw_handle(&b);
        let ints = (raw as *mut c_int).add(3 + 1);
        // every single contract int mutated: refused (or equal in effect: usage/flags informational) but never a crash
        for i in 0..24 {
            let old = *ints.add(i);
            for v in [0, -1, 1, i32::MAX, i32::MIN, old ^ 0x10] {
                *ints.add(i) = v;
                let e = (m.import_buffer)(raw, &mut out);
                if e == NONE {
                    assert!([20, 21, 22, 23, 17, 16].contains(&i) || v == old, "int {i} = {v:#x} was accepted");
                    (m.free_buffer)(out);
                } else {
                    assert_eq!(e, BAD_BUFFER, "int {i} = {v:#x}");
                }
            }
            *ints.add(i) = old;
        }
        // header fields of the native_handle itself
        let h = &mut *raw;
        for (ver, nf, ni) in [(0, 1, 24), (12, 0, 24), (12, 5, 24), (12, 1, 23), (12, 1, 100000), (12, -1, 24), (12, 1, -1)] {
            let (v0, f0, i0) = (h.version, h.num_fds, h.num_ints);
            (h.version, h.num_fds, h.num_ints) = (ver, nf, ni);
            assert_eq!((m.import_buffer)(raw, &mut out), BAD_BUFFER, "{ver} {nf} {ni}");
            (h.version, h.num_fds, h.num_ints) = (v0, f0, i0);
        }
        // a closed fd, and an fd of a different object
        let fd0 = (raw as *mut c_int).add(3);
        let saved = *fd0;
        *fd0 = -1;
        assert_eq!((m.import_buffer)(raw, &mut out), BAD_BUFFER);
        let other = a.allocate(&desc(64, 8, hal::RGBA_8888, 0x33)).unwrap();
        *fd0 = other.fds[0].as_raw_fd();
        assert_eq!((m.import_buffer)(raw, &mut out), BAD_BUFFER, "ids of the other buffer's page do not match the handle");
        // a pipe is not a buffer
        let mut pp = [0; 2];
        libc::pipe(pp.as_mut_ptr());
        *fd0 = pp[0];
        assert_eq!((m.import_buffer)(raw, &mut out), BAD_BUFFER);
        libc::close(pp[0]);
        libc::close(pp[1]);
        *fd0 = saved;
        // still fine afterwards
        assert_eq!((m.import_buffer)(raw, &mut out), NONE);
        (m.free_buffer)(out);
        free_raw(raw);
    }
}

#[test]
fn the_reserved_region_is_shared_and_sized() {
    let m = need_mapper!();
    let a = Allocator::new(MemfdBacking);
    let mut d = desc(16, 16, hal::RGBA_8888, 0x33);
    d.reserved_size = 5000;
    let b = a.allocate(&d).unwrap();
    let h1 = import(m, &b);
    let h2 = import(m, &b);
    // SAFETY: valid handles; the region is `size` bytes.
    unsafe {
        let (mut r1, mut r2): (*mut c_void, *mut c_void) = (std::ptr::null_mut(), std::ptr::null_mut());
        let (mut s1, mut s2) = (0u64, 0u64);
        assert_eq!((m.reserved)(h1, &mut r1, &mut s1), NONE);
        assert_eq!((m.reserved)(h2, &mut r2, &mut s2), NONE);
        assert_eq!((s1, s2), (5000, 5000));
        assert_eq!(r1 as usize % 8, 0, "word aligned");
        std::ptr::write_bytes(r1 as *mut u8, 0x5a, 5000);
        assert_eq!(*(r2 as *const u8).add(4999), 0x5a);
        (m.free_buffer)(h1);
        (m.free_buffer)(h2);
    }
}

unsafe extern "C" fn collect(ctx: *mut c_void, t: MetadataType, v: *const c_void, n: usize) {
    // SAFETY: the library passes a valid string and buffer.
    unsafe {
        let name = CStr::from_ptr(t.name).to_str().unwrap();
        assert_eq!(name, STD);
        (*(ctx as *mut Vec<(i64, Vec<u8>)>)).push((t.value, std::slice::from_raw_parts(v as *const u8, n).to_vec()));
    }
}
unsafe extern "C" fn begin(ctx: *mut c_void) {
    // SAFETY: the context is our counter.
    unsafe { *(ctx as *mut usize) += 1 };
}

#[test]
fn list_and_dump() {
    let m = need_mapper!();
    let a = Allocator::new(MemfdBacking);
    let b = a.allocate(&desc(40, 30, hal::BGRA_8888, 0x33)).unwrap();
    let h = import(m, &b);
    // SAFETY: valid handles, callbacks and contexts.
    unsafe {
        let mut list: *const MetadataTypeDescription = std::ptr::null();
        let mut n = 0usize;
        assert_eq!((m.list)(&mut list, &mut n), NONE);
        assert_eq!(n, 23);
        let l = std::slice::from_raw_parts(list, n);
        for (i, d) in l.iter().enumerate() {
            assert_eq!(d.metadata_type.value, i as i64 + 1);
            assert_eq!(CStr::from_ptr(d.metadata_type.name).to_str().unwrap(), STD);
            assert!(d.is_gettable);
            assert_eq!(d.is_settable, [16, 17, 18, 19, 20, 21, 22].contains(&d.metadata_type.value), "type {}", d.metadata_type.value);
            assert_eq!(d.reserved, [0; 32]);
            assert!(d.description.is_null());
        }
        let mut got: Vec<(i64, Vec<u8>)> = vec![];
        assert_eq!((m.dump_buffer)(h, collect, &mut got as *mut _ as *mut c_void), NONE);
        // every type with a non-empty value is dumped (the unset SMPTE ones are not), and equals getStandardMetadata
        let types: Vec<i64> = got.iter().map(|g| g.0).collect();
        assert_eq!(types, (1..=18).chain(23..=23).collect::<Vec<_>>());
        for (t, v) in &got {
            assert_eq!(&get(m, h, *t), v, "type {t}");
        }
        // dumpAll: one begin per imported buffer
        let b2 = a.allocate(&desc(8, 8, hal::RGBA_8888, 0x33)).unwrap();
        let h2 = import(m, &b2);
        let mut begins = 0usize;
        let mut all: Vec<(i64, Vec<u8>)> = vec![];
        struct Ctx<'a>(&'a mut usize, &'a mut Vec<(i64, Vec<u8>)>);
        unsafe extern "C" fn b_cb(c: *mut c_void) {
            // SAFETY: the context is a Ctx.
            unsafe { *(*(c as *mut Ctx)).0 += 1 };
        }
        unsafe extern "C" fn d_cb(c: *mut c_void, t: MetadataType, v: *const c_void, n: usize) {
            // SAFETY: as above.
            unsafe { (*(c as *mut Ctx)).1.push((t.value, std::slice::from_raw_parts(v as *const u8, n).to_vec())) };
        }
        let mut ctx = Ctx(&mut begins, &mut all);
        assert_eq!((m.dump_all)(b_cb, d_cb, &mut ctx as *mut _ as *mut c_void), NONE);
        assert!(begins >= 2, "{begins}");
        let _ = begin;
        (m.free_buffer)(h);
        (m.free_buffer)(h2);
    }
}

#[test]
fn every_supported_format_imports_locks_and_reports_consistent_layouts() {
    let m = need_mapper!();
    let a = Allocator::new(MemfdBacking);
    for &f in format::SUPPORTED_FORMATS {
        let (w, hh) = if f == hal::BLOB { (4097, 1) } else { (67, 31) };
        let b = a.allocate(&desc(w, hh, f, usage::GPU_TEXTURE | 0x33)).unwrap();
        let h = import(m, &b);
        // SAFETY: valid handle.
        unsafe {
            let layout = format::compute_layout(w as u32, hh as u32, f).unwrap();
            let pl = planes_of(m, h);
            assert_eq!(pl.len(), layout.nplanes as usize, "format {f:#x}");
            for (i, p) in pl.iter().enumerate() {
                assert_eq!((p.offset, p.stride, p.size), (layout.planes[i].offset as i64, layout.planes[i].stride as i64, layout.planes[i].size as i64), "format {f:#x} plane {i}");
            }
            let mut base: *mut c_void = std::ptr::null_mut();
            assert_eq!((m.lock)(h, RW, whole(), -1, &mut base), NONE, "format {f:#x}");
            // touch the first and last byte of the pixel area
            *(base as *mut u8) = 1;
            let last = layout.data_len as usize - 1;
            *(base as *mut u8).add(last) = 2;
            let mut fence = 0;
            assert_eq!((m.unlock)(h, &mut fence), NONE);
            assert_eq!(u64_of(m, h, 3), w as u64);
            (m.free_buffer)(h);
        }
    }
}

#[test]
fn threads_hammer_the_registry() {
    let m = need_mapper!();
    let a = std::sync::Arc::new(Allocator::new(MemfdBacking));
    let b = a.allocate(&desc(64, 64, hal::RGBA_8888, 0x33)).unwrap();
    let shared = import(m, &b) as usize;
    let b = std::sync::Arc::new(b);
    let ts: Vec<_> = (0..8)
        .map(|t| {
            let a = a.clone();
            let b = b.clone();
            std::thread::spawn(move || {
                let m = &mapper().unwrap().0.v5;
                for i in 0..150 {
                    let own = a.allocate(&desc(32 + t, 16, hal::RGBA_8888, 0x33)).unwrap();
                    let h = import(m, &own);
                    let mut p: *mut c_void = std::ptr::null_mut();
                    // SAFETY: valid handles.
                    unsafe {
                        assert_eq!((m.lock)(h, RW, whole(), -1, &mut p), NONE);
                        *(p as *mut u32) = i;
                        let mut f = 0;
                        assert_eq!((m.unlock)(h, &mut f), NONE);
                        // the shared buffer: concurrent metadata writes and reads
                        let ds = rbgralloc::golden::get("DATASPACE_DISPLAY_P3");
                        assert_eq!((m.set_standard)(shared as BufferHandle, 17, ds.as_ptr() as *const c_void, ds.len()), NONE);
                        assert_eq!(get(m, shared as BufferHandle, 17), ds);
                        let h3 = import(m, &b);
                        assert_eq!((m.free_buffer)(h3), NONE);
                        assert_eq!((m.free_buffer)(h), NONE);
                    }
                }
            })
        })
        .collect();
    for t in ts {
        t.join().unwrap();
    }
    // SAFETY: still valid.
    unsafe { assert_eq!((m.free_buffer)(shared as BufferHandle), NONE) };
}

#[allow(dead_code)]
fn keep(_: impl IntoRawFd) {}
