//! The allocator core: validate a `BufferDescriptorInfo`, lay the buffer out, get memory from a [`Backing`], write the
//! metadata page, and produce the fds + the 24 ints of `rubisco_gralloc_handle_v1`. No binder in here.

use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::backing::Backing;
use crate::shared::format::{self, LayoutError, hal, usage};
use crate::shared::handle::{HandleV1, NUM_INTS};
use crate::shared::page;

/// `android.hardware.graphics.allocator.AllocationError` (the service specific error codes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AllocError {
    BadDescriptor = 0,
    NoResources = 1,
    Unsupported = 2,
}

impl From<LayoutError> for AllocError {
    fn from(e: LayoutError) -> Self {
        match e {
            LayoutError::BadDescriptor => AllocError::BadDescriptor,
            LayoutError::Unsupported => AllocError::Unsupported,
        }
    }
}

/// `BufferDescriptorInfo` (graphics/allocator/aidl).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Descriptor {
    /// Up to the first NUL of the 128 bytes the client sent.
    pub name: Vec<u8>,
    pub width: i32,
    pub height: i32,
    pub layer_count: i32,
    pub format: i32,
    pub usage: u64,
    pub reserved_size: i64,
    /// `additionalOptions` (name, value): none are understood.
    pub additional_options: Vec<(String, i64)>,
}

/// What `allocate` produced.
pub struct Buffer {
    /// One fd per plane (dups of one object).
    pub fds: Vec<OwnedFd>,
    pub ints: [i32; NUM_INTS],
    /// `AllocationResult.stride`: pixels per row.
    pub stride: i32,
}

/// A validated request.
#[derive(Clone, Copy, Debug)]
pub struct Plan {
    pub layout: format::Layout,
    pub header: page::Header,
    /// Bytes of the whole object: pixels + metadata page + reserved region.
    pub total: u64,
}

pub struct IdGen {
    high: u64,
    next: AtomicU64,
}

impl IdGen {
    pub fn new() -> Self {
        let mut r = [0u8; 4];
        // SAFETY: a plain getrandom into a 4 byte array.
        let n = unsafe { libc::getrandom(r.as_mut_ptr() as *mut libc::c_void, 4, 0) };
        let mut high = u32::from_le_bytes(r) as u64;
        if n != 4 {
            // no entropy source: the clock is unique enough across restarts
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1);
            high = (t ^ (t >> 32)) & 0xffff_ffff;
        }
        IdGen { high: high << 32, next: AtomicU64::new(1) }
    }
    pub fn next(&self) -> u64 {
        self.high | (self.next.fetch_add(1, Ordering::Relaxed) & 0xffff_ffff)
    }
}

impl Default for IdGen {
    fn default() -> Self {
        Self::new()
    }
}

pub struct Allocator {
    backing: Box<dyn Backing>,
    ids: IdGen,
}

/// The suffix of `mapper.<suffix>.so`: `IAllocator::getIMapperLibrarySuffix`.
pub const MAPPER_SUFFIX: &str = "rubisco";

impl Allocator {
    pub fn new(backing: impl Backing) -> Self {
        Allocator { backing: Box::new(backing), ids: IdGen::new() }
    }

    pub fn backing_kind(&self) -> &'static str {
        self.backing.kind()
    }

    /// Validates a descriptor and computes where everything goes.
    pub fn plan(&self, d: &Descriptor) -> Result<Plan, AllocError> {
        if d.width <= 0 || d.height <= 0 || d.layer_count < 1 || d.reserved_size < 0 || d.format == hal::UNSPECIFIED {
            return Err(AllocError::BadDescriptor);
        }
        if d.layer_count != 1 {
            return Err(AllocError::Unsupported);
        }
        // "The allocator must report isSupported() == false and reject any allocations with unrecognized buffer usages /
        // options" (BufferDescriptorInfo.aidl); protected memory does not exist here.
        if d.usage & !usage::VALID_BITS != 0 || d.usage & usage::PROTECTED != 0 || !d.additional_options.is_empty() {
            return Err(AllocError::Unsupported);
        }
        let fmt = format::resolve_format(d.format, d.usage);
        let layout = format::compute_layout(d.width as u32, d.height as u32, fmt)?;
        let page_len = page::page_len_for(d.reserved_size as u64).ok_or(AllocError::Unsupported)?;
        let mut total = layout.meta_offset as u64 + page_len as u64;
        // The phone's GPU stack (Mesa freedreno on msm, verified on the OnePlus 6T) refuses to import a single-plane linear dma-buf
        // (EGL_BAD_ALLOC "createImageFromDmaBufs failed") smaller than stride * align_up(height, 16): the buffer's size, taken from the
        // dma-buf itself, must cover the rows its image layout pads to. Pad the END of the allocation (after the metadata page, so every offset
        // stays where it was). Costs at most 15 rows.
        if layout.nplanes == 1 {
            let gpu_min = layout.planes[0].stride as u64 * (d.height as u64).next_multiple_of(16);
            total = total.max(gpu_min.next_multiple_of(4096));
        }
        if total > i32::MAX as u64 {
            return Err(AllocError::Unsupported);
        }
        let header = page::Header {
            page_len,
            flags: 0,
            usage: d.usage,
            width: d.width as u32,
            height: d.height as u32,
            layers: 1,
            format_requested: d.format,
            format_resolved: fmt,
            pixel_stride: layout.pixel_stride,
            reserved_size: d.reserved_size as u64,
            reserved_offset: page::FIXED_LEN,
            name_len: 0,
            alloc_size: total,
            id: 0,
        };
        Ok(Plan { layout, header, total })
    }

    pub fn is_supported(&self, d: &Descriptor) -> bool {
        self.plan(d).is_ok()
    }

    pub fn allocate(&self, d: &Descriptor) -> Result<Buffer, AllocError> {
        let mut plan = self.plan(d)?;
        plan.header.id = self.ids.next();
        let label = String::from_utf8_lossy(&d.name).into_owned();
        let fd = self.backing.allocate(plan.total, &label).map_err(|_| AllocError::NoResources)?;
        write_page(&fd, &plan, &d.name).map_err(|_| AllocError::NoResources)?;
        let l = &plan.layout;
        let mut h = HandleV1 {
            fourcc: l.fourcc,
            nplanes: l.nplanes as u32,
            modifier: l.modifier,
            pixel_stride: l.pixel_stride,
            hal_format: d.format,
            usage_lo: d.usage as u32,
            flags: 0,
            id: plan.header.id,
            ..Default::default()
        };
        for (i, p) in l.planes().iter().enumerate() {
            h.stride[i] = p.stride;
            h.offset[i] = p.offset;
            h.size[i] = p.size;
        }
        let mut fds = Vec::with_capacity(l.nplanes as usize);
        for _ in 1..l.nplanes {
            fds.push(fd.try_clone().map_err(|_| AllocError::NoResources)?);
        }
        fds.insert(0, fd);
        Ok(Buffer { fds, ints: h.to_ints(), stride: l.pixel_stride as i32 })
    }
}

/// Maps the metadata page of the new object and initialises it.
fn write_page(fd: &OwnedFd, plan: &Plan, name: &[u8]) -> std::io::Result<()> {
    let off = plan.layout.meta_offset as libc::off_t;
    let len = plan.header.page_len as usize;
    // SAFETY: mapping a fresh object we just created at a page aligned offset inside its length.
    let p = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd.as_raw_fd(), off) };
    if p == libc::MAP_FAILED {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `p` is `len >= 4096` writable bytes, page (so 8 byte) aligned.
    unsafe {
        page::init(p as *mut u8, &plan.header, name);
        libc::munmap(p, len);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backing::MemfdBacking;
    use crate::shared::handle::HandleV1;

    fn desc(w: i32, h: i32, f: i32, u: u64) -> Descriptor {
        Descriptor { name: b"unit".to_vec(), width: w, height: h, layer_count: 1, format: f, usage: u, ..Default::default() }
    }

    #[test]
    fn allocates_an_rgba_buffer_with_consistent_everything() {
        let a = Allocator::new(MemfdBacking);
        let b = a.allocate(&desc(1080, 1920, hal::RGBA_8888, 0x933)).unwrap();
        assert_eq!(b.fds.len(), 1);
        assert_eq!(b.stride, 1088);
        let h = HandleV1::from_ints(&b.ints, 1).unwrap();
        assert_eq!(h.fourcc, u32::from_le_bytes(*b"AB24"));
        assert_eq!(h.stride[0], 1088 * 4);
        assert_eq!(h.size[0], 1088 * 4 * 1920);
        assert_eq!(h.pixel_stride, 1088);
        assert_eq!(h.hal_format, 1);
        assert_eq!(h.usage_lo, 0x933);
        assert_ne!(h.id, 0);
        // the object is pixels + one metadata page
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: fstat on an fd we own.
        assert_eq!(unsafe { libc::fstat(b.fds[0].as_raw_fd(), &mut st) }, 0);
        assert_eq!(st.st_size as u64, h.meta_offset() + 4096);
        assert_eq!(h.meta_offset() % 4096, 0);
    }

    #[test]
    fn the_metadata_page_of_the_object_is_valid_and_shared() {
        let a = Allocator::new(MemfdBacking);
        let b = a.allocate(&desc(64, 32, hal::BGRA_8888, usage::GPU_TEXTURE)).unwrap();
        let h = HandleV1::from_ints(&b.ints, 1).unwrap();
        // SAFETY: mapping the page of an object we own; reading what `write_page` wrote.
        unsafe {
            let p = libc::mmap(std::ptr::null_mut(), 4096, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, b.fds[0].as_raw_fd(), h.meta_offset() as libc::off_t);
            assert_ne!(p, libc::MAP_FAILED);
            let hd = page::parse(p as *const u8, 4096).unwrap();
            assert_eq!((hd.width, hd.height, hd.layers, hd.format_requested, hd.format_resolved), (64, 32, 1, hal::BGRA_8888, hal::BGRA_8888));
            assert_eq!(hd.usage, usage::GPU_TEXTURE);
            assert_eq!(hd.id, h.id);
            assert_eq!(hd.alloc_size, h.meta_offset() + 4096);
            assert_eq!(hd.pixel_stride, 64);
            let mut n = [0u8; page::NAME_CAP];
            let len = page::name(p as *const u8, hd.name_len, &mut n);
            assert_eq!(&n[..len], b"unit");
            libc::munmap(p, 4096);
        }
    }

    #[test]
    fn multi_plane_buffers_get_one_dup_per_plane_of_the_same_object() {
        let a = Allocator::new(MemfdBacking);
        let b = a.allocate(&desc(640, 480, hal::YCBCR_420_888, usage::VIDEO_ENCODER)).unwrap();
        assert_eq!(b.fds.len(), 2);
        let h = HandleV1::from_ints(&b.ints, 2).unwrap();
        assert_eq!(h.fourcc, u32::from_le_bytes(*b"NV12"));
        assert_eq!(h.offset[1], 640 * 480);
        let (mut s0, mut s1): (libc::stat, libc::stat) = unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
        // SAFETY: fstat on fds we own.
        unsafe {
            libc::fstat(b.fds[0].as_raw_fd(), &mut s0);
            libc::fstat(b.fds[1].as_raw_fd(), &mut s1);
        }
        assert_eq!((s0.st_dev, s0.st_ino), (s1.st_dev, s1.st_ino));
        assert_ne!(b.fds[0].as_raw_fd(), b.fds[1].as_raw_fd());
    }

    #[test]
    fn implementation_defined_is_resolved_but_reported_as_requested() {
        let a = Allocator::new(MemfdBacking);
        let b = a.allocate(&desc(128, 128, hal::IMPLEMENTATION_DEFINED, usage::GPU_TEXTURE | usage::COMPOSER_OVERLAY)).unwrap();
        let h = HandleV1::from_ints(&b.ints, 1).unwrap();
        assert_eq!(h.hal_format, hal::IMPLEMENTATION_DEFINED);
        assert_eq!(h.fourcc, u32::from_le_bytes(*b"XB24"));
    }

    #[test]
    fn refusals_map_to_the_aidl_errors() {
        let a = Allocator::new(MemfdBacking);
        assert_eq!(a.plan(&desc(0, 10, hal::RGBA_8888, 0)).err(), Some(AllocError::BadDescriptor));
        assert_eq!(a.plan(&desc(10, -1, hal::RGBA_8888, 0)).err(), Some(AllocError::BadDescriptor));
        assert_eq!(a.plan(&desc(10, 10, hal::UNSPECIFIED, 0)).err(), Some(AllocError::BadDescriptor));
        assert_eq!(a.plan(&desc(10, 10, 0x7777, 0)).err(), Some(AllocError::Unsupported));
        assert_eq!(a.plan(&desc(10, 10, hal::RGBA_8888, usage::PROTECTED)).err(), Some(AllocError::Unsupported));
        assert_eq!(a.plan(&desc(10, 10, hal::RGBA_8888, 1 << 19)).err(), Some(AllocError::Unsupported));
        let mut d = desc(10, 10, hal::RGBA_8888, 0);
        d.layer_count = 2;
        assert_eq!(a.plan(&d).err(), Some(AllocError::Unsupported));
        d.layer_count = 0;
        assert_eq!(a.plan(&d).err(), Some(AllocError::BadDescriptor));
        let mut d = desc(10, 10, hal::RGBA_8888, 0);
        d.additional_options.push(("android.hardware.graphics.common.Compression".into(), 1));
        assert!(!a.is_supported(&d));
        let mut d = desc(10, 10, hal::RGBA_8888, 0);
        d.reserved_size = -1;
        assert_eq!(a.plan(&d).err(), Some(AllocError::BadDescriptor));
        d.reserved_size = 1 << 40;
        assert_eq!(a.plan(&d).err(), Some(AllocError::Unsupported));
        assert!(a.plan(&desc(16384, 16384, hal::RGBA_8888, 0)).is_ok(), "exactly 1 GiB of pixels is the largest accepted");
        assert_eq!(a.plan(&desc(16384, 16384, hal::RGBA_FP16, 0)).err(), Some(AllocError::Unsupported), "2 GiB");
    }

    #[test]
    fn a_reserved_region_extends_the_page() {
        let a = Allocator::new(MemfdBacking);
        let mut d = desc(32, 32, hal::RGBA_8888, 0);
        d.reserved_size = 5000;
        let p = a.plan(&d).unwrap();
        assert_eq!(p.header.page_len, 12288);
        let b = a.allocate(&d).unwrap();
        let h = HandleV1::from_ints(&b.ints, 1).unwrap();
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: fstat on an fd we own.
        unsafe { libc::fstat(b.fds[0].as_raw_fd(), &mut st) };
        assert_eq!(st.st_size as u64, h.meta_offset() + 12288);
    }

    #[test]
    fn ids_are_unique() {
        let a = Allocator::new(MemfdBacking);
        let d = desc(8, 8, hal::RGBA_8888, 0);
        let ids: std::collections::HashSet<u64> = (0..50).map(|_| HandleV1::from_ints(&a.allocate(&d).unwrap().ints, 1).unwrap().id).collect();
        assert_eq!(ids.len(), 50);
    }

    #[test]
    fn every_supported_format_allocates() {
        let a = Allocator::new(MemfdBacking);
        for &f in format::SUPPORTED_FORMATS {
            let (w, h) = if f == hal::BLOB { (5000, 1) } else { (67, 31) };
            let b = a.allocate(&desc(w, h, f, usage::GPU_TEXTURE | 0x30 | 0x3)).unwrap_or_else(|e| panic!("{f:#x}: {e:?}"));
            HandleV1::from_ints(&b.ints, b.fds.len()).unwrap();
        }
    }
}
