//! `mapper.rubisco.so`: the AIMapper (`android.hardware.graphics.mapper` stable-C, `AIMAPPER_VERSION_5`) of the Rubisco
//! gralloc. libui's `Gralloc5.cpp` loads it (`/vendor/lib64/hw/mapper.<suffix>.so`, the suffix comes from
//! `IAllocator::getIMapperLibrarySuffix`) and calls `AIMapper_loadIMapper`.
//!
//! `no_std`, depends only on bionic (libc.so): the size of the library is a few KB. Everything about buffers (formats,
//! the `rubisco_gralloc_handle_v1` ints, the metadata page, the standard metadata codecs) is `src/shared` of the
//! `rbgralloc` crate, included by `#[path]`, so the allocator service and this library cannot disagree.
//!
//! Imported handle = the raw handle with process-local data appended:
//! `native_handle { version=12, numFds=n, numInts=24+4, fds[n], ints[24] (the v1 contract), ints[4] local }` where the
//! local ints are `"RMLL"`, a pointer to this process's [`Local`] (2 ints), and a check word. `getTransportSize` reports
//! `(n, 24)`, so only the contract travels. Each import dups the fds and maps the metadata page of the buffer object
//! (shared by every process holding the buffer: this is where `setMetadata` lives); the pixels are mapped on the first
//! `lock` and stay mapped until `freeBuffer`.

#![no_std]
#![feature(lang_items)]
#![allow(internal_features)]
#![allow(non_snake_case, non_camel_case_types, dead_code, clippy::missing_safety_doc)]

#[path = "../../src/shared/mod.rs"]
mod shared;

use core::cell::UnsafeCell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::panic::PanicInfo;
use core::ptr::{null, null_mut};

use shared::format::{self, Layout};
use shared::handle::{HandleV1, NUM_INTS};
use shared::meta::{self, Info, err};
use shared::page::{self, Mutable};

/// No unwinding exists here (`panic = abort`, every panic aborts) but code of `core` that was compiled with landing pads
/// still names the personality routine, and it would stay an undefined symbol that bionic's linker refuses at dlopen.
#[lang = "eh_personality"]
extern "C" fn eh_personality() {}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    // SAFETY: abort never returns.
    unsafe { libc::abort() }
}

// ---- the stable-C ABI (IMapper.h) ------------------------------------------------------------------------------------

/// `native_handle_t` (cutils/native_handle.h)
#[repr(C)]
pub struct NativeHandle {
    version: c_int,
    num_fds: c_int,
    num_ints: c_int,
    data: [c_int; 0],
}
type BufferHandle = *const NativeHandle;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ARect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MetadataType {
    name: *const c_char,
    value: i64,
}

#[repr(C)]
pub struct MetadataTypeDescription {
    metadata_type: MetadataType,
    description: *const c_char,
    is_gettable: bool,
    is_settable: bool,
    reserved: [u8; 32],
}

type DumpBufferCallback = unsafe extern "C" fn(*mut c_void, MetadataType, *const c_void, usize);
type BeginDumpBufferCallback = unsafe extern "C" fn(*mut c_void);

#[repr(C)]
pub struct AIMapperV5 {
    import_buffer: unsafe extern "C" fn(*const NativeHandle, *mut BufferHandle) -> i32,
    free_buffer: unsafe extern "C" fn(BufferHandle) -> i32,
    get_transport_size: unsafe extern "C" fn(BufferHandle, *mut u32, *mut u32) -> i32,
    lock: unsafe extern "C" fn(BufferHandle, u64, ARect, c_int, *mut *mut c_void) -> i32,
    unlock: unsafe extern "C" fn(BufferHandle, *mut c_int) -> i32,
    flush_locked_buffer: unsafe extern "C" fn(BufferHandle) -> i32,
    reread_locked_buffer: unsafe extern "C" fn(BufferHandle) -> i32,
    get_metadata: unsafe extern "C" fn(BufferHandle, MetadataType, *mut c_void, usize) -> i32,
    get_standard_metadata: unsafe extern "C" fn(BufferHandle, i64, *mut c_void, usize) -> i32,
    set_metadata: unsafe extern "C" fn(BufferHandle, MetadataType, *const c_void, usize) -> i32,
    set_standard_metadata: unsafe extern "C" fn(BufferHandle, i64, *const c_void, usize) -> i32,
    list_supported_metadata_types: unsafe extern "C" fn(*mut *const MetadataTypeDescription, *mut usize) -> i32,
    dump_buffer: unsafe extern "C" fn(BufferHandle, DumpBufferCallback, *mut c_void) -> i32,
    dump_all_buffers: unsafe extern "C" fn(BeginDumpBufferCallback, DumpBufferCallback, *mut c_void) -> i32,
    get_reserved_region: unsafe extern "C" fn(BufferHandle, *mut *mut c_void, *mut u64) -> i32,
}

/// `AIMapper`: `alignas(alignof(max_align_t)) AIMapper_Version version; AIMapperV5 v5;` (v5 follows at offset 8: an
/// `alignas` on a member does not pad it).
#[repr(C, align(16))]
pub struct AIMapper {
    version: u32,
    v5: AIMapperV5,
}

pub const AIMAPPER_VERSION_5: u32 = 5;

// ---- process-local state -----------------------------------------------------------------------------------------------

const LOCAL_MAGIC: i32 = 0x4c4c_4d52; // "RMLL"
const EXTRA_INTS: usize = 4;
const NATIVE_HANDLE_VERSION: c_int = size_of::<NativeHandle>() as c_int; // 12
const MAX_INTS: c_int = 64;

/// One imported buffer. malloc'd; linked in [`REG`].
struct Local {
    next: *mut Local,
    handle: *mut NativeHandle,
    nfds: usize,
    h: HandleV1,
    hdr: page::Header,
    layout: Layout,
    /// the metadata page (+ reserved region), mapped from import to free
    page: *mut u8,
    page_len: usize,
    /// the pixel area, mapped by the first lock
    data: *mut u8,
    data_len: usize,
    locks: u32,
    /// does the buffer object take `DMA_BUF_IOCTL_SYNC` (a dma-buf: yes, a memfd: no)
    sync: bool,
}

struct Registry {
    mutex: UnsafeCell<libc::pthread_mutex_t>,
    head: UnsafeCell<*mut Local>,
}
// SAFETY: every access to `head` and to any `Local` goes through `mutex`.
unsafe impl Sync for Registry {}

static REG: Registry = Registry { mutex: UnsafeCell::new(libc::PTHREAD_MUTEX_INITIALIZER), head: UnsafeCell::new(null_mut()) };

struct Guard;
impl Guard {
    fn new() -> Guard {
        // SAFETY: a statically initialised pthread mutex.
        unsafe { libc::pthread_mutex_lock(REG.mutex.get()) };
        Guard
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        // SAFETY: we hold it.
        unsafe { libc::pthread_mutex_unlock(REG.mutex.get()) };
    }
}

/// Finds the [`Local`] of an imported handle. The registry lock must be held (`_g`).
unsafe fn find(_g: &Guard, h: BufferHandle) -> *mut Local {
    if h.is_null() {
        return null_mut();
    }
    // SAFETY: the list is only touched under the lock; entries are live until unlinked.
    unsafe {
        let mut p = *REG.head.get();
        while !p.is_null() {
            if (*p).handle as BufferHandle == h {
                return p;
            }
            p = (*p).next;
        }
    }
    null_mut()
}

unsafe fn handle_ints<'a>(h: *const NativeHandle) -> &'a [i32] {
    // SAFETY: the caller vouched that `h` is a native_handle with `num_fds` fds then `num_ints` ints.
    unsafe {
        let hh = &*h;
        core::slice::from_raw_parts((h as *const c_int).add(3 + hh.num_fds as usize), hh.num_ints as usize)
    }
}
unsafe fn handle_fds<'a>(h: *const NativeHandle) -> &'a [i32] {
    // SAFETY: as above.
    unsafe { core::slice::from_raw_parts((h as *const c_int).add(3), (*h).num_fds as usize) }
}

// ---- import / free -----------------------------------------------------------------------------------------------------

unsafe fn dup_cloexec(fd: c_int) -> c_int {
    // SAFETY: plain fcntl.
    unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) }
}

unsafe extern "C" fn import_buffer(raw: *const NativeHandle, out: *mut BufferHandle) -> i32 {
    if raw.is_null() || out.is_null() {
        return err::BAD_BUFFER;
    }
    // SAFETY: `raw` is a native_handle by the HAL contract; we only trust its counts after checking them.
    unsafe {
        let r = &*raw;
        if r.version != NATIVE_HANDLE_VERSION || !(1..=4).contains(&r.num_fds) || r.num_ints < NUM_INTS as c_int || r.num_ints > MAX_INTS {
            return err::BAD_BUFFER;
        }
        let ints = handle_ints(raw);
        let fds = handle_fds(raw);
        let Ok(h) = HandleV1::from_ints(ints, fds.len()) else { return err::BAD_BUFFER };
        if fds.iter().any(|&f| f < 0) {
            return err::BAD_BUFFER;
        }
        // every plane must be the same object (we only ever allocate one BO per buffer) and big enough
        let mut st0: libc::stat = core::mem::zeroed();
        if libc::fstat(fds[0], &mut st0) != 0 {
            return err::BAD_BUFFER;
        }
        for &f in &fds[1..] {
            let mut st: libc::stat = core::mem::zeroed();
            if libc::fstat(f, &mut st) != 0 || st.st_ino != st0.st_ino || st.st_dev != st0.st_dev {
                return err::BAD_BUFFER;
            }
        }
        let meta_off = h.meta_offset();
        if (st0.st_size as u64) < meta_off + page::FIXED_LEN as u64 {
            return err::BAD_BUFFER;
        }
        // dup the fds into the imported handle (the caller keeps its raw handle)
        let total = size_of::<NativeHandle>() + 4 * (fds.len() + NUM_INTS + EXTRA_INTS);
        let blk = libc::calloc(1, total) as *mut NativeHandle;
        if blk.is_null() {
            return err::NO_RESOURCES;
        }
        let local = libc::calloc(1, size_of::<Local>()) as *mut Local;
        if local.is_null() {
            libc::free(blk as *mut c_void);
            return err::NO_RESOURCES;
        }
        let bfds = (blk as *mut c_int).add(3);
        let mut ndup = 0;
        for &f in fds {
            let d = dup_cloexec(f);
            if d < 0 {
                break;
            }
            *bfds.add(ndup) = d;
            ndup += 1;
        }
        let fail = |code: i32, mapped: *mut u8, maplen: usize| -> i32 {
            if !mapped.is_null() {
                libc::munmap(mapped as *mut c_void, maplen);
            }
            for i in 0..ndup {
                libc::close(*bfds.add(i));
            }
            libc::free(local as *mut c_void);
            libc::free(blk as *mut c_void);
            code
        };
        if ndup != fds.len() {
            return fail(err::NO_RESOURCES, null_mut(), 0);
        }
        // the metadata page: validate it, then keep it mapped (the reserved region may extend it)
        let fd0 = *bfds;
        let mut pg = libc::mmap(null_mut(), page::FIXED_LEN as usize, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd0, meta_off as libc::off_t);
        if pg == libc::MAP_FAILED {
            return fail(err::NO_RESOURCES, null_mut(), 0);
        }
        let Ok(hdr) = page::parse(pg as *const u8, page::FIXED_LEN as usize) else { return fail(err::BAD_BUFFER, pg as *mut u8, page::FIXED_LEN as usize) };
        let mut page_len = page::FIXED_LEN as usize;
        if hdr.page_len as usize > page_len {
            if meta_off + hdr.page_len as u64 > st0.st_size as u64 {
                return fail(err::BAD_BUFFER, pg as *mut u8, page_len);
            }
            libc::munmap(pg, page_len);
            page_len = hdr.page_len as usize;
            pg = libc::mmap(null_mut(), page_len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd0, meta_off as libc::off_t);
            if pg == libc::MAP_FAILED {
                return fail(err::NO_RESOURCES, null_mut(), 0);
            }
        }
        // the page and the handle must describe the same buffer, and the layout must be what the allocator computes
        let layout = match format::compute_layout(hdr.width, hdr.height, hdr.format_resolved) {
            Ok(l) => l,
            Err(_) => return fail(err::BAD_BUFFER, pg as *mut u8, page_len),
        };
        let mut ok = hdr.id == h.id
            && hdr.layers == 1
            && format::resolve_format(hdr.format_requested, hdr.usage) == hdr.format_resolved
            && hdr.format_requested == h.hal_format
            && hdr.pixel_stride == layout.pixel_stride
            && layout.pixel_stride == h.pixel_stride
            && layout.fourcc == h.fourcc
            && layout.modifier == h.modifier
            && layout.nplanes as u32 == h.nplanes
            && layout.meta_offset as u64 == meta_off
            && hdr.alloc_size <= st0.st_size as u64;
        for (i, p) in layout.planes().iter().enumerate() {
            ok &= p.stride == h.stride[i] && p.offset == h.offset[i] && p.size == h.size[i];
        }
        if !ok {
            return fail(err::BAD_BUFFER, pg as *mut u8, page_len);
        }
        // probe whether the object is a dma-buf: DMA_BUF_IOCTL_SYNC answers ENOTTY on anything else
        let probe = DmaBufSync { flags: DMA_BUF_SYNC_START | DMA_BUF_SYNC_READ };
        let sync = libc::ioctl(fd0, DMA_BUF_IOCTL_SYNC as _, &probe as *const DmaBufSync) == 0;
        if sync {
            let end = DmaBufSync { flags: DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ };
            libc::ioctl(fd0, DMA_BUF_IOCTL_SYNC as _, &end as *const DmaBufSync);
        }
        // the imported handle: header, dup'd fds, the 24 contract ints, then the local ints
        (*blk).version = NATIVE_HANDLE_VERSION;
        (*blk).num_fds = fds.len() as c_int;
        (*blk).num_ints = (NUM_INTS + EXTRA_INTS) as c_int;
        let bints = bfds.add(fds.len());
        for (i, &v) in ints.iter().take(NUM_INTS).enumerate() {
            *bints.add(i) = v;
        }
        let lp = local as usize as u64;
        *bints.add(NUM_INTS) = LOCAL_MAGIC;
        *bints.add(NUM_INTS + 1) = lp as u32 as i32;
        *bints.add(NUM_INTS + 2) = (lp >> 32) as u32 as i32;
        *bints.add(NUM_INTS + 3) = (lp as u32 ^ (lp >> 32) as u32 ^ LOCAL_MAGIC as u32) as i32;
        (*local).handle = blk;
        (*local).nfds = fds.len();
        (*local).h = h;
        (*local).hdr = hdr;
        (*local).layout = layout;
        (*local).page = pg as *mut u8;
        (*local).page_len = page_len;
        (*local).sync = sync;
        let _g = Guard::new();
        (*local).next = *REG.head.get();
        *REG.head.get() = local;
        *out = blk as BufferHandle;
    }
    err::NONE
}

unsafe extern "C" fn free_buffer(buffer: BufferHandle) -> i32 {
    // SAFETY: registry accesses are under the lock; the entry is unlinked before it is torn down.
    unsafe {
        let l;
        {
            let g = Guard::new();
            l = find(&g, buffer);
            if l.is_null() {
                return err::BAD_BUFFER;
            }
            let mut pp: *mut *mut Local = REG.head.get();
            while *pp != l {
                pp = &mut (**pp).next;
            }
            *pp = (*l).next;
        }
        if !(*l).data.is_null() {
            libc::munmap((*l).data as *mut c_void, (*l).data_len);
        }
        libc::munmap((*l).page as *mut c_void, (*l).page_len);
        for &f in handle_fds((*l).handle) {
            libc::close(f);
        }
        libc::free((*l).handle as *mut c_void);
        libc::free(l as *mut c_void);
    }
    err::NONE
}

unsafe extern "C" fn get_transport_size(buffer: BufferHandle, num_fds: *mut u32, num_ints: *mut u32) -> i32 {
    // SAFETY: lock held; out pointers are the caller's.
    unsafe {
        let g = Guard::new();
        let l = find(&g, buffer);
        if l.is_null() || num_fds.is_null() || num_ints.is_null() {
            return err::BAD_BUFFER;
        }
        *num_fds = (*l).nfds as u32;
        *num_ints = NUM_INTS as u32;
    }
    err::NONE
}

// ---- lock / unlock -----------------------------------------------------------------------------------------------------

/// `struct dma_buf_sync` and its ioctl (linux/dma-buf.h): `DMA_BUF_IOCTL_SYNC = _IOW('b', 0, struct dma_buf_sync)`.
#[repr(C)]
struct DmaBufSync {
    flags: u64,
}
const DMA_BUF_IOCTL_SYNC: u64 = 0x4008_6200;
const DMA_BUF_SYNC_READ: u64 = 1;
const DMA_BUF_SYNC_WRITE: u64 = 2;
const DMA_BUF_SYNC_START: u64 = 0;
const DMA_BUF_SYNC_END: u64 = 4;

const CPU_READ_MASK: u64 = shared::format::usage::CPU_READ_MASK;
const CPU_WRITE_MASK: u64 = shared::format::usage::CPU_WRITE_MASK;

unsafe fn wait_fence(fence: c_int) -> bool {
    if fence < 0 {
        return true;
    }
    let mut p = libc::pollfd { fd: fence, events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd.
    let r = unsafe { libc::poll(&mut p, 1, 10_000) };
    // SAFETY: closing the fence we own (ownership was passed to us).
    unsafe { libc::close(fence) };
    r > 0
}

unsafe extern "C" fn lock(buffer: BufferHandle, cpu_usage: u64, region: ARect, acquire_fence: c_int, out_data: *mut *mut c_void) -> i32 {
    // SAFETY: lock held for the whole call; mmap on our own dup'd fd.
    unsafe {
        // the fence is ours to close on every path
        let fence_ok = wait_fence(acquire_fence);
        let g = Guard::new();
        let l = find(&g, buffer);
        if l.is_null() || out_data.is_null() {
            return err::BAD_BUFFER;
        }
        if cpu_usage == 0 || cpu_usage & !(CPU_READ_MASK | CPU_WRITE_MASK) != 0 {
            return err::BAD_VALUE;
        }
        let (w, h) = ((*l).hdr.width as i32, (*l).hdr.height as i32);
        let whole = region.left == 0 && region.top == 0 && region.right == 0 && region.bottom == 0;
        if !whole && (region.left < 0 || region.top < 0 || region.right > w || region.bottom > h || region.left > region.right || region.top > region.bottom) {
            return err::BAD_VALUE;
        }
        if !fence_ok {
            return err::NO_RESOURCES;
        }
        if (*l).data.is_null() {
            let len = (*l).layout.meta_offset as usize;
            let p = libc::mmap(null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, *handle_fds((*l).handle).as_ptr(), 0);
            if p == libc::MAP_FAILED {
                return err::NO_RESOURCES;
            }
            (*l).data = p as *mut u8;
            (*l).data_len = len;
        }
        if (*l).sync && (*l).locks == 0 {
            let mut f = DMA_BUF_SYNC_START;
            if cpu_usage & CPU_READ_MASK != 0 {
                f |= DMA_BUF_SYNC_READ;
            }
            if cpu_usage & CPU_WRITE_MASK != 0 {
                f |= DMA_BUF_SYNC_WRITE;
            }
            let s = DmaBufSync { flags: f };
            libc::ioctl(*handle_fds((*l).handle).as_ptr(), DMA_BUF_IOCTL_SYNC as _, &s as *const DmaBufSync);
        }
        (*l).locks += 1;
        *out_data = (*l).data as *mut c_void;
    }
    err::NONE
}

unsafe extern "C" fn unlock(buffer: BufferHandle, release_fence: *mut c_int) -> i32 {
    // SAFETY: lock held.
    unsafe {
        let g = Guard::new();
        let l = find(&g, buffer);
        if l.is_null() || (*l).locks == 0 {
            return err::BAD_BUFFER;
        }
        (*l).locks -= 1;
        if (*l).sync && (*l).locks == 0 {
            let s = DmaBufSync { flags: DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ | DMA_BUF_SYNC_WRITE };
            libc::ioctl(*handle_fds((*l).handle).as_ptr(), DMA_BUF_IOCTL_SYNC as _, &s as *const DmaBufSync);
        }
        if !release_fence.is_null() {
            *release_fence = -1;
        }
    }
    err::NONE
}

unsafe extern "C" fn flush_locked_buffer(buffer: BufferHandle) -> i32 {
    // SAFETY: lock held. The mapping is coherent (shared memory / dma-buf synced at unlock): nothing to flush.
    unsafe {
        let g = Guard::new();
        let l = find(&g, buffer);
        if l.is_null() || (*l).locks == 0 { err::BAD_BUFFER } else { err::NONE }
    }
}

unsafe extern "C" fn reread_locked_buffer(buffer: BufferHandle) -> i32 {
    // SAFETY: as above.
    unsafe { flush_locked_buffer(buffer) }
}

// ---- metadata ----------------------------------------------------------------------------------------------------------

static STD_NAME_C: &[u8] = b"android.hardware.graphics.common.StandardMetadataType\0";

unsafe fn is_standard(t: MetadataType) -> bool {
    if t.name.is_null() {
        return false;
    }
    // SAFETY: a NUL terminated string by the ABI.
    unsafe { libc::strcmp(t.name, STD_NAME_C.as_ptr() as *const c_char) == 0 }
}

/// A copy of everything the encoders need, so that no lock is held while the caller's callbacks run.
struct Snapshot {
    h: HandleV1,
    hdr: page::Header,
    layout: Layout,
    mutable: Mutable,
    name: [u8; page::NAME_CAP],
    name_len: usize,
}

impl Snapshot {
    unsafe fn of(l: *const Local) -> Snapshot {
        // SAFETY: the registry lock is held by the caller; the page stays mapped while the Local is linked.
        unsafe {
            let mut name = [0u8; page::NAME_CAP];
            let name_len = page::name((*l).page, (*l).hdr.name_len, &mut name);
            Snapshot { h: (*l).h, hdr: (*l).hdr, layout: (*l).layout, mutable: page::read_mutable((*l).page), name, name_len }
        }
    }
    fn info(&self) -> Info<'_> {
        Info {
            id: self.h.id,
            name: &self.name[..self.name_len],
            width: self.hdr.width as u64,
            height: self.hdr.height as u64,
            layers: self.hdr.layers as u64,
            format_requested: self.hdr.format_requested,
            usage: self.hdr.usage,
            alloc_size: self.hdr.alloc_size,
            protected: self.h.protected() as u64,
            layout: &self.layout,
            mutable: &self.mutable,
        }
    }
}

unsafe extern "C" fn get_standard_metadata(buffer: BufferHandle, t: i64, dest: *mut c_void, size: usize) -> i32 {
    // SAFETY: lock held while the snapshot is taken; `dest` is the caller's buffer of `size` bytes.
    unsafe {
        let snap = {
            let g = Guard::new();
            let l = find(&g, buffer);
            if l.is_null() {
                return -err::BAD_BUFFER;
            }
            Snapshot::of(l)
        };
        let (d, n) = if dest.is_null() { (null_mut(), 0) } else { (dest as *mut u8, size) };
        meta::encode_standard(t, &snap.info(), d, n)
    }
}

unsafe extern "C" fn get_metadata(buffer: BufferHandle, t: MetadataType, dest: *mut c_void, size: usize) -> i32 {
    // SAFETY: forwarded.
    unsafe {
        if !is_standard(t) {
            // an unknown buffer is still reported as such first
            let g = Guard::new();
            return if find(&g, buffer).is_null() { -err::BAD_BUFFER } else { -err::UNSUPPORTED };
        }
        get_standard_metadata(buffer, t.value, dest, size)
    }
}

unsafe extern "C" fn set_standard_metadata(buffer: BufferHandle, t: i64, bytes: *const c_void, size: usize) -> i32 {
    // SAFETY: lock held; `bytes` is the caller's buffer.
    unsafe {
        let g = Guard::new();
        let l = find(&g, buffer);
        if l.is_null() {
            return err::BAD_BUFFER;
        }
        let b: &[u8] = if bytes.is_null() || size == 0 { &[] } else { core::slice::from_raw_parts(bytes as *const u8, size) };
        meta::apply_set((*l).page, (*l).layout.nplanes as usize, t, b)
    }
}

unsafe extern "C" fn set_metadata(buffer: BufferHandle, t: MetadataType, bytes: *const c_void, size: usize) -> i32 {
    // SAFETY: forwarded.
    unsafe {
        if !is_standard(t) {
            let g = Guard::new();
            return if find(&g, buffer).is_null() { err::BAD_BUFFER } else { err::UNSUPPORTED };
        }
        set_standard_metadata(buffer, t.value, bytes, size)
    }
}

struct SyncDescs([MetadataTypeDescription; 23]);
// SAFETY: immutable statics (the raw pointers point to 'static strings).
unsafe impl Sync for SyncDescs {}

const fn desc(t: i64) -> MetadataTypeDescription {
    MetadataTypeDescription {
        metadata_type: MetadataType { name: STD_NAME_C.as_ptr() as *const c_char, value: t },
        description: null(),
        is_gettable: true,
        is_settable: meta::is_settable(t),
        reserved: [0; 32],
    }
}

static DESCS: SyncDescs = SyncDescs([
    desc(1),
    desc(2),
    desc(3),
    desc(4),
    desc(5),
    desc(6),
    desc(7),
    desc(8),
    desc(9),
    desc(10),
    desc(11),
    desc(12),
    desc(13),
    desc(14),
    desc(15),
    desc(16),
    desc(17),
    desc(18),
    desc(19),
    desc(20),
    desc(21),
    desc(22),
    desc(23),
]);

unsafe extern "C" fn list_supported_metadata_types(out_list: *mut *const MetadataTypeDescription, out_n: *mut usize) -> i32 {
    if out_list.is_null() || out_n.is_null() {
        return err::UNSUPPORTED;
    }
    // SAFETY: out pointers are the caller's; DESCS is 'static.
    unsafe {
        *out_list = DESCS.0.as_ptr();
        *out_n = DESCS.0.len();
    }
    err::NONE
}

unsafe fn dump_snapshot(snap: &Snapshot, cb: DumpBufferCallback, ctx: *mut c_void) {
    let mut buf = [0u8; 4096];
    let info = snap.info();
    for t in 1..=meta::ty::LAST {
        // SAFETY: `buf` is 4096 writable bytes.
        let n = unsafe { meta::encode_standard(t, &info, buf.as_mut_ptr(), buf.len()) };
        if n > 0 && n as usize <= buf.len() {
            // SAFETY: the caller's callback, called with a valid buffer.
            unsafe { cb(ctx, MetadataType { name: STD_NAME_C.as_ptr() as *const c_char, value: t }, buf.as_ptr() as *const c_void, n as usize) };
        }
    }
}

unsafe extern "C" fn dump_buffer(buffer: BufferHandle, cb: DumpBufferCallback, ctx: *mut c_void) -> i32 {
    // SAFETY: lock held only while snapshotting.
    unsafe {
        let snap = {
            let g = Guard::new();
            let l = find(&g, buffer);
            if l.is_null() {
                return err::BAD_BUFFER;
            }
            Snapshot::of(l)
        };
        dump_snapshot(&snap, cb, ctx);
    }
    err::NONE
}

unsafe extern "C" fn dump_all_buffers(begin: BeginDumpBufferCallback, cb: DumpBufferCallback, ctx: *mut c_void) -> i32 {
    // SAFETY: the registry is walked under the lock; snapshots are copied out so callbacks run unlocked.
    unsafe {
        let mut done = 0usize;
        loop {
            let snap = {
                let _g = Guard::new();
                let mut p = *REG.head.get();
                let mut i = 0;
                while !p.is_null() && i < done {
                    p = (*p).next;
                    i += 1;
                }
                if p.is_null() {
                    break;
                }
                Snapshot::of(p)
            };
            done += 1;
            begin(ctx);
            dump_snapshot(&snap, cb, ctx);
        }
    }
    err::NONE
}

unsafe extern "C" fn get_reserved_region(buffer: BufferHandle, out_region: *mut *mut c_void, out_size: *mut u64) -> i32 {
    // SAFETY: lock held; out pointers are the caller's.
    unsafe {
        let g = Guard::new();
        let l = find(&g, buffer);
        if l.is_null() || out_region.is_null() || out_size.is_null() {
            return err::BAD_BUFFER;
        }
        *out_region = (*l).page.add(page::FIXED_LEN as usize) as *mut c_void;
        *out_size = (*l).hdr.reserved_size;
    }
    err::NONE
}

// ---- the entry point -----------------------------------------------------------------------------------------------------

static MAPPER: AIMapper = AIMapper {
    version: AIMAPPER_VERSION_5,
    v5: AIMapperV5 {
        import_buffer,
        free_buffer,
        get_transport_size,
        lock,
        unlock,
        flush_locked_buffer,
        reread_locked_buffer,
        get_metadata,
        get_standard_metadata,
        set_metadata,
        set_standard_metadata,
        list_supported_metadata_types,
        dump_buffer,
        dump_all_buffers,
        get_reserved_region,
    },
};

struct SyncPtr(*const AIMapper);
// SAFETY: points at an immutable static.
unsafe impl Sync for SyncPtr {}

/// `AIMapper_Error AIMapper_loadIMapper(AIMapper* _Nullable* _Nonnull outImplementation)`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn AIMapper_loadIMapper(out: *mut *const AIMapper) -> i32 {
    if out.is_null() {
        return err::BAD_VALUE;
    }
    // SAFETY: `out` is the caller's pointer slot.
    unsafe { *out = &MAPPER };
    err::NONE
}
