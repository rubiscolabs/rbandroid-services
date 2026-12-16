//! The **metadata page**: what a Rubisco graphic buffer carries beyond the 24 ints of `rubisco_gralloc_handle_v1`.
//!
//! It lives at the end of the buffer object (memfd, or dma-heap buffer on the phone) so that it is shared by every
//! process that holds the buffer: `Mapper::setMetadata` in one process is seen by the others (IMapper.h: "Buffer
//! metadata must be global ... we recommend allocating an extra page of shared memory"). Layout (little endian, one
//! 4096 byte page, followed by the client's *reserved region*):
//!
//! ```text
//!    0 u32 magic "RBGM"      4 u32 version 1       8 u32 page_len (page + reserved region, multiple of 4096)
//!   12 u32 flags            16 u64 usage          24 u32 width   28 u32 height   32 u32 layers
//!   36 i32 requested PixelFormat   40 i32 resolved PixelFormat   44 u32 pixel_stride
//!   48 u64 reserved_size    56 u32 reserved_offset (from the start of the page, 4096)   60 u32 name_len (<=127)
//!   64 u64 allocation size of the whole object (pixels + page + reserved)   72 u64 buffer id
//!  128 u32 seq (seqlock of the mutable block)
//!  132 i32 dataspace  136 i32 blend mode  140 u32 crop_count  144 i32 crop[4][4] (left top right bottom per plane)
//!  208 u32 smpte2086_set  212 f32[10]    252 u32 cta861_3_set  256 f32[2]
//!  264 u32 smpte2094_40_len  268 u8[1024]    1292 u32 smpte2094_10_len  1296 u8[1024]
//! 2432 u8[128] name (NUL padded)
//! 4096 reserved region
//! ```
//!
//! The immutable part is written once by the allocator before the buffer is handed out. The mutable block is written
//! by clients with a seqlock (`seq` odd while a writer is inside; readers retry, bounded) because IMapper offers no other
//! synchronisation. All accessors take a raw pointer to the start of the page.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU32, Ordering};

use super::format::PAGE;

pub const MAGIC: u32 = u32::from_le_bytes(*b"RBGM");
pub const VERSION: u32 = 1;
pub const FIXED_LEN: u32 = PAGE;

pub const OFF_MAGIC: usize = 0;
pub const OFF_VERSION: usize = 4;
pub const OFF_PAGE_LEN: usize = 8;
pub const OFF_FLAGS: usize = 12;
pub const OFF_USAGE: usize = 16;
pub const OFF_WIDTH: usize = 24;
pub const OFF_HEIGHT: usize = 28;
pub const OFF_LAYERS: usize = 32;
pub const OFF_FMT_REQ: usize = 36;
pub const OFF_FMT_RES: usize = 40;
pub const OFF_PIXEL_STRIDE: usize = 44;
pub const OFF_RESERVED_SIZE: usize = 48;
pub const OFF_RESERVED_OFF: usize = 56;
pub const OFF_NAME_LEN: usize = 60;
pub const OFF_ALLOC_SIZE: usize = 64;
pub const OFF_ID: usize = 72;
pub const OFF_SEQ: usize = 128;
pub const OFF_DATASPACE: usize = 132;
pub const OFF_BLEND: usize = 136;
pub const OFF_CROP_COUNT: usize = 140;
pub const OFF_CROP: usize = 144;
pub const OFF_S2086_SET: usize = 208;
pub const OFF_S2086: usize = 212;
pub const OFF_CTA_SET: usize = 252;
pub const OFF_CTA: usize = 256;
pub const OFF_S40_LEN: usize = 264;
pub const OFF_S40: usize = 268;
pub const OFF_S10_LEN: usize = 1292;
pub const OFF_S10: usize = 1296;
pub const OFF_NAME: usize = 2432;
pub const NAME_CAP: usize = 128;
/// Largest SMPTE 2094 payload kept.
pub const HDR_MAX: usize = 1024;

/// Every immutable field of the page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Header {
    pub page_len: u32,
    pub flags: u32,
    pub usage: u64,
    pub width: u32,
    pub height: u32,
    pub layers: u32,
    pub format_requested: i32,
    pub format_resolved: i32,
    pub pixel_stride: u32,
    pub reserved_size: u64,
    pub reserved_offset: u32,
    pub name_len: u32,
    pub alloc_size: u64,
    pub id: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageError {
    Magic,
    Version,
    Corrupt,
}

/// Length of the page + reserved region for a client reserved size, in bytes (a multiple of 4096).
pub fn page_len_for(reserved_size: u64) -> Option<u32> {
    let total = (FIXED_LEN as u64).checked_add(reserved_size.checked_add(15)? & !15)?;
    let total = total.checked_add(PAGE as u64 - 1)? & !(PAGE as u64 - 1);
    if total > (64 << 20) {
        return None;
    }
    Some(total as u32)
}

unsafe fn rd32(base: *const u8, off: usize) -> u32 {
    // SAFETY: the caller guarantees `base..base+4096` is mapped and `off` is a multiple of 4 below that.
    unsafe { read_volatile(base.add(off) as *const u32) }
}
unsafe fn wr32(base: *mut u8, off: usize, v: u32) {
    // SAFETY: as `rd32`.
    unsafe { write_volatile(base.add(off) as *mut u32, v) }
}
unsafe fn rd64(base: *const u8, off: usize) -> u64 {
    // SAFETY: as `rd32`; `off` is a multiple of 8 below 4096.
    unsafe { read_volatile(base.add(off) as *const u64) }
}
unsafe fn wr64(base: *mut u8, off: usize, v: u64) {
    // SAFETY: as `rd64`.
    unsafe { write_volatile(base.add(off) as *mut u64, v) }
}

/// Initialises a zeroed page (what the allocator does before handing the buffer out). `name` is cut at the first NUL
/// and at 127 bytes.
///
/// # Safety
/// `base` must point to at least `hdr.page_len` writable bytes (>= 4096), 8 byte aligned.
pub unsafe fn init(base: *mut u8, hdr: &Header, name: &[u8]) {
    let n = name.iter().position(|&c| c == 0).unwrap_or(name.len()).min(NAME_CAP - 1);
    // SAFETY: per the function contract.
    unsafe {
        wr32(base, OFF_VERSION, VERSION);
        wr32(base, OFF_PAGE_LEN, hdr.page_len);
        wr32(base, OFF_FLAGS, hdr.flags);
        wr64(base, OFF_USAGE, hdr.usage);
        wr32(base, OFF_WIDTH, hdr.width);
        wr32(base, OFF_HEIGHT, hdr.height);
        wr32(base, OFF_LAYERS, hdr.layers);
        wr32(base, OFF_FMT_REQ, hdr.format_requested as u32);
        wr32(base, OFF_FMT_RES, hdr.format_resolved as u32);
        wr32(base, OFF_PIXEL_STRIDE, hdr.pixel_stride);
        wr64(base, OFF_RESERVED_SIZE, hdr.reserved_size);
        wr32(base, OFF_RESERVED_OFF, FIXED_LEN);
        wr32(base, OFF_NAME_LEN, n as u32);
        wr64(base, OFF_ALLOC_SIZE, hdr.alloc_size);
        wr64(base, OFF_ID, hdr.id);
        for (i, &c) in name[..n].iter().enumerate() {
            write_volatile(base.add(OFF_NAME + i), c);
        }
        // the magic last: a reader that sees it sees a complete header
        core::sync::atomic::fence(Ordering::Release);
        wr32(base, OFF_MAGIC, MAGIC);
    }
}

/// Reads and validates the immutable header. `avail` is how many bytes are mapped at `base`.
///
/// # Safety
/// `base` must point to at least `avail` readable bytes, 8 byte aligned, and `avail >= 4096`.
pub unsafe fn parse(base: *const u8, avail: usize) -> Result<Header, PageError> {
    if avail < FIXED_LEN as usize {
        return Err(PageError::Corrupt);
    }
    // SAFETY: per the function contract.
    unsafe {
        if rd32(base, OFF_MAGIC) != MAGIC {
            return Err(PageError::Magic);
        }
        core::sync::atomic::fence(Ordering::Acquire);
        if rd32(base, OFF_VERSION) != VERSION {
            return Err(PageError::Version);
        }
        let h = Header {
            page_len: rd32(base, OFF_PAGE_LEN),
            flags: rd32(base, OFF_FLAGS),
            usage: rd64(base, OFF_USAGE),
            width: rd32(base, OFF_WIDTH),
            height: rd32(base, OFF_HEIGHT),
            layers: rd32(base, OFF_LAYERS),
            format_requested: rd32(base, OFF_FMT_REQ) as i32,
            format_resolved: rd32(base, OFF_FMT_RES) as i32,
            pixel_stride: rd32(base, OFF_PIXEL_STRIDE),
            reserved_size: rd64(base, OFF_RESERVED_SIZE),
            reserved_offset: rd32(base, OFF_RESERVED_OFF),
            name_len: rd32(base, OFF_NAME_LEN),
            alloc_size: rd64(base, OFF_ALLOC_SIZE),
            id: rd64(base, OFF_ID),
        };
        if h.name_len as usize >= NAME_CAP || h.reserved_offset != FIXED_LEN || h.page_len % PAGE != 0 || h.page_len < FIXED_LEN {
            return Err(PageError::Corrupt);
        }
        if page_len_for(h.reserved_size) != Some(h.page_len) {
            return Err(PageError::Corrupt);
        }
        Ok(h)
    }
}

/// Copies the buffer's name (at most 127 bytes) into `out`; returns its length.
///
/// # Safety
/// As [`parse`]; `n` must come from a header that [`parse`] accepted.
pub unsafe fn name(base: *const u8, n: u32, out: &mut [u8; NAME_CAP]) -> usize {
    let n = (n as usize).min(NAME_CAP - 1);
    for (i, o) in out.iter_mut().take(n).enumerate() {
        // SAFETY: `OFF_NAME + i < 4096`, mapped by the contract.
        *o = unsafe { read_volatile(base.add(OFF_NAME + i)) };
    }
    n
}

// ---- the mutable block --------------------------------------------------------------------------------------------

/// A consistent copy of the mutable metadata.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mutable {
    pub dataspace: i32,
    pub blend_mode: i32,
    /// 0 = never set: the crop of every plane is its full size.
    pub crop_count: u32,
    pub crop: [[i32; 4]; 4],
    pub smpte2086: Option<[f32; 10]>,
    pub cta861_3: Option<[f32; 2]>,
    pub smpte2094_40_len: u32,
    pub smpte2094_40: [u8; HDR_MAX],
    pub smpte2094_10_len: u32,
    pub smpte2094_10: [u8; HDR_MAX],
}

impl Default for Mutable {
    fn default() -> Self {
        Mutable {
            dataspace: 0, // Dataspace::UNKNOWN
            blend_mode: 0, // BlendMode::INVALID
            crop_count: 0,
            crop: [[0; 4]; 4],
            smpte2086: None,
            cta861_3: None,
            smpte2094_40_len: 0,
            smpte2094_40: [0; HDR_MAX],
            smpte2094_10_len: 0,
            smpte2094_10: [0; HDR_MAX],
        }
    }
}

const SPINS: u32 = 4096;

/// Reads the whole mutable block consistently (retrying while a writer is inside; gives up after a bounded number of
/// tries and returns the last read, so a writer that died inside cannot hang a reader).
///
/// # Safety
/// `base` must point at a mapped page of at least 4096 readable bytes, 8 byte aligned.
pub unsafe fn read_mutable(base: *const u8) -> Mutable {
    // SAFETY: the seq word is aligned and inside the page.
    let seq = unsafe { AtomicU32::from_ptr(base.add(OFF_SEQ) as *mut u32) };
    let mut m = Mutable::default();
    for _ in 0..SPINS {
        let s1 = seq.load(Ordering::Acquire);
        if s1 & 1 != 0 {
            core::hint::spin_loop();
            continue;
        }
        // SAFETY: all offsets are inside the first page and aligned for their type.
        unsafe {
            m.dataspace = rd32(base, OFF_DATASPACE) as i32;
            m.blend_mode = rd32(base, OFF_BLEND) as i32;
            m.crop_count = rd32(base, OFF_CROP_COUNT).min(4);
            for p in 0..4 {
                for k in 0..4 {
                    m.crop[p][k] = rd32(base, OFF_CROP + (p * 4 + k) * 4) as i32;
                }
            }
            m.smpte2086 = if rd32(base, OFF_S2086_SET) != 0 {
                let mut f = [0f32; 10];
                for (i, v) in f.iter_mut().enumerate() {
                    *v = f32::from_bits(rd32(base, OFF_S2086 + i * 4));
                }
                Some(f)
            } else {
                None
            };
            m.cta861_3 = if rd32(base, OFF_CTA_SET) != 0 {
                Some([f32::from_bits(rd32(base, OFF_CTA)), f32::from_bits(rd32(base, OFF_CTA + 4))])
            } else {
                None
            };
            m.smpte2094_40_len = rd32(base, OFF_S40_LEN).min(HDR_MAX as u32);
            for i in 0..m.smpte2094_40_len as usize {
                m.smpte2094_40[i] = read_volatile(base.add(OFF_S40 + i));
            }
            m.smpte2094_10_len = rd32(base, OFF_S10_LEN).min(HDR_MAX as u32);
            for i in 0..m.smpte2094_10_len as usize {
                m.smpte2094_10[i] = read_volatile(base.add(OFF_S10 + i));
            }
        }
        core::sync::atomic::fence(Ordering::Acquire);
        if seq.load(Ordering::Relaxed) == s1 {
            return m;
        }
    }
    m
}

/// One change of the mutable block.
#[derive(Clone, Copy, Debug)]
pub enum Update<'a> {
    Dataspace(i32),
    BlendMode(i32),
    Crop(&'a [[i32; 4]]),
    Smpte2086(Option<[f32; 10]>),
    Cta861_3(Option<[f32; 2]>),
    Smpte2094_40(Option<&'a [u8]>),
    Smpte2094_10(Option<&'a [u8]>),
}

/// Applies an update under the seqlock. Returns `false` if a payload does not fit (`Smpte2094_*` > 1024 bytes,
/// more than 4 crops).
///
/// # Safety
/// `base` must point at a mapped page of at least 4096 writable bytes, 8 byte aligned.
pub unsafe fn write_mutable(base: *mut u8, u: Update<'_>) -> bool {
    match u {
        Update::Crop(c) if c.len() > 4 => return false,
        Update::Smpte2094_40(Some(b)) | Update::Smpte2094_10(Some(b)) if b.len() > HDR_MAX => return false,
        _ => {}
    }
    // SAFETY: the seq word is aligned and inside the page.
    let seq = unsafe { AtomicU32::from_ptr(base.add(OFF_SEQ) as *mut u32) };
    // take the write side: even -> odd (`own` is the odd value we hold). A writer that died inside leaves it odd:
    // after a bounded wait we take it over.
    let own;
    let mut spins = 0u32;
    loop {
        let s = seq.load(Ordering::Relaxed);
        if s & 1 == 0 {
            if seq.compare_exchange(s, s.wrapping_add(1), Ordering::Acquire, Ordering::Relaxed).is_ok() {
                own = s.wrapping_add(1);
                break;
            }
        } else {
            spins += 1;
            if spins > SPINS * 4 && seq.compare_exchange(s, s.wrapping_add(2), Ordering::Acquire, Ordering::Relaxed).is_ok() {
                own = s.wrapping_add(2);
                break;
            }
        }
        core::hint::spin_loop();
    }
    // SAFETY: offsets are inside the first page and aligned for their type.
    unsafe {
        match u {
            Update::Dataspace(v) => wr32(base, OFF_DATASPACE, v as u32),
            Update::BlendMode(v) => wr32(base, OFF_BLEND, v as u32),
            Update::Crop(c) => {
                for (p, r) in c.iter().enumerate() {
                    for k in 0..4 {
                        wr32(base, OFF_CROP + (p * 4 + k) * 4, r[k] as u32);
                    }
                }
                wr32(base, OFF_CROP_COUNT, c.len() as u32);
            }
            Update::Smpte2086(v) => {
                if let Some(f) = v {
                    for (i, x) in f.iter().enumerate() {
                        wr32(base, OFF_S2086 + i * 4, x.to_bits());
                    }
                }
                wr32(base, OFF_S2086_SET, v.is_some() as u32);
            }
            Update::Cta861_3(v) => {
                if let Some(f) = v {
                    wr32(base, OFF_CTA, f[0].to_bits());
                    wr32(base, OFF_CTA + 4, f[1].to_bits());
                }
                wr32(base, OFF_CTA_SET, v.is_some() as u32);
            }
            Update::Smpte2094_40(v) => {
                if let Some(b) = v {
                    for (i, &c) in b.iter().enumerate() {
                        write_volatile(base.add(OFF_S40 + i), c);
                    }
                }
                wr32(base, OFF_S40_LEN, v.map_or(0, |b| b.len() as u32));
            }
            Update::Smpte2094_10(v) => {
                if let Some(b) = v {
                    for (i, &c) in b.iter().enumerate() {
                        write_volatile(base.add(OFF_S10 + i), c);
                    }
                }
                wr32(base, OFF_S10_LEN, v.map_or(0, |b| b.len() as u32));
            }
        }
    }
    seq.store(own.wrapping_add(1), Ordering::Release);
    true
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec;

    /// 8 byte aligned zeroed page
    fn page() -> std::vec::Vec<u64> {
        vec![0u64; 4096 / 8]
    }
    fn hdr() -> Header {
        Header {
            page_len: 4096,
            flags: 1,
            usage: 0x1_0000_0933,
            width: 1080,
            height: 1920,
            layers: 1,
            format_requested: 0x22,
            format_resolved: 2,
            pixel_stride: 1088,
            reserved_size: 0,
            reserved_offset: 4096,
            name_len: 0,
            alloc_size: 9_000_000,
            id: 0xabcdef0123456789,
        }
    }

    #[test]
    fn init_and_parse_round_trip() {
        let mut p = page();
        let base = p.as_mut_ptr() as *mut u8;
        // SAFETY: a 4096 byte aligned-to-8 buffer.
        unsafe {
            assert_eq!(parse(base, 4096), Err(PageError::Magic), "an unwritten page is refused");
            init(base, &hdr(), b"SurfaceView[com.x/.Main]#0\0garbage");
            let h = parse(base, 4096).unwrap();
            let mut want = hdr();
            want.name_len = 26;
            assert_eq!(h, want);
            let mut out = [0u8; NAME_CAP];
            let n = name(base, h.name_len, &mut out);
            assert_eq!(&out[..n], b"SurfaceView[com.x/.Main]#0");
        }
    }

    #[test]
    fn golden_header_bytes() {
        let mut p = page();
        let base = p.as_mut_ptr() as *mut u8;
        // SAFETY: as above.
        unsafe { init(base, &hdr(), b"ab") };
        let b: &[u8] = unsafe { core::slice::from_raw_parts(base, 4096) };
        assert_eq!(&b[0..4], b"RBGM");
        assert_eq!(&b[4..8], &[1, 0, 0, 0]);
        assert_eq!(&b[8..12], &4096u32.to_le_bytes());
        assert_eq!(&b[16..24], &0x1_0000_0933u64.to_le_bytes());
        assert_eq!(&b[24..28], &1080u32.to_le_bytes());
        assert_eq!(&b[60..64], &2u32.to_le_bytes());
        assert_eq!(&b[72..80], &0xabcdef0123456789u64.to_le_bytes());
        assert_eq!(&b[OFF_NAME..OFF_NAME + 3], b"ab\0");
    }

    #[test]
    fn page_len_rules() {
        assert_eq!(page_len_for(0), Some(4096));
        assert_eq!(page_len_for(1), Some(8192));
        assert_eq!(page_len_for(4096), Some(8192));
        assert_eq!(page_len_for(4097), Some(12288));
        assert_eq!(page_len_for(u64::MAX), None);
        assert_eq!(page_len_for(1 << 30), None);
    }

    #[test]
    fn corrupt_headers_are_refused() {
        let mut p = page();
        let base = p.as_mut_ptr() as *mut u8;
        // SAFETY: as above.
        unsafe {
            init(base, &hdr(), b"x");
            assert!(parse(base, 4096).is_ok());
            assert_eq!(parse(base, 4095), Err(PageError::Corrupt));
            *(base.add(OFF_VERSION) as *mut u32) = 9;
            assert_eq!(parse(base, 4096), Err(PageError::Version));
            *(base.add(OFF_VERSION) as *mut u32) = 1;
            *(base.add(OFF_NAME_LEN) as *mut u32) = 500;
            assert_eq!(parse(base, 4096), Err(PageError::Corrupt));
            *(base.add(OFF_NAME_LEN) as *mut u32) = 1;
            *(base.add(OFF_PAGE_LEN) as *mut u32) = 5000;
            assert_eq!(parse(base, 4096), Err(PageError::Corrupt));
            *(base.add(OFF_PAGE_LEN) as *mut u32) = 4096;
            *(base.add(OFF_RESERVED_SIZE) as *mut u64) = 100; // page_len does not fit the reserved size
            assert_eq!(parse(base, 4096), Err(PageError::Corrupt));
        }
    }

    #[test]
    fn mutable_block_round_trip() {
        let mut p = page();
        let base = p.as_mut_ptr() as *mut u8;
        // SAFETY: as above.
        unsafe {
            init(base, &hdr(), b"m");
            let d = read_mutable(base);
            assert_eq!(d, Mutable::default());
            assert!(write_mutable(base, Update::Dataspace(0x0801_0000)));
            assert!(write_mutable(base, Update::BlendMode(2)));
            assert!(write_mutable(base, Update::Crop(&[[1, 2, 3, 4], [5, 6, 7, 8]])));
            assert!(write_mutable(base, Update::Smpte2086(Some([0.68, 0.32, 0.265, 0.69, 0.15, 0.06, 0.3127, 0.329, 1000.0, 0.005]))));
            assert!(write_mutable(base, Update::Cta861_3(Some([1000.0, 400.0]))));
            assert!(write_mutable(base, Update::Smpte2094_40(Some(&[1, 2, 3]))));
            assert!(write_mutable(base, Update::Smpte2094_10(Some(&[9; 1024]))));
            assert!(!write_mutable(base, Update::Smpte2094_10(Some(&[9; 1025]))), "oversized payload refused");
            assert!(!write_mutable(base, Update::Crop(&[[0; 4]; 5])));
            let m = read_mutable(base);
            assert_eq!(m.dataspace, 0x0801_0000);
            assert_eq!(m.blend_mode, 2);
            assert_eq!(m.crop_count, 2);
            assert_eq!(m.crop[1], [5, 6, 7, 8]);
            assert_eq!(m.smpte2086.unwrap()[8], 1000.0);
            assert_eq!(m.cta861_3, Some([1000.0, 400.0]));
            assert_eq!(&m.smpte2094_40[..m.smpte2094_40_len as usize], &[1, 2, 3]);
            assert_eq!(m.smpte2094_10_len, 1024);
            // unset again
            assert!(write_mutable(base, Update::Smpte2086(None)));
            assert!(write_mutable(base, Update::Cta861_3(None)));
            assert!(write_mutable(base, Update::Smpte2094_40(None)));
            let m = read_mutable(base);
            assert_eq!((m.smpte2086, m.cta861_3, m.smpte2094_40_len), (None, None, 0));
            // seq is even again and advanced twice per write
            assert_eq!(*(base.add(OFF_SEQ) as *const u32) % 2, 0);
        }
    }

    #[test]
    fn a_writer_that_died_inside_does_not_hang_anyone() {
        let mut p = page();
        let base = p.as_mut_ptr() as *mut u8;
        // SAFETY: as above.
        unsafe {
            init(base, &hdr(), b"m");
            *(base.add(OFF_SEQ) as *mut u32) = 7; // odd: a writer is "inside" forever
            let _ = read_mutable(base); // returns after the bounded retries
            assert!(write_mutable(base, Update::Dataspace(5)), "the next writer takes the lock over");
            assert_eq!(read_mutable(base).dataspace, 5);
            assert_eq!(*(base.add(OFF_SEQ) as *const u32) % 2, 0);
        }
    }

    #[test]
    fn concurrent_writers_and_readers_see_consistent_snapshots() {
        use std::sync::Arc;
        use std::thread;
        let mut p = page();
        let base = p.as_mut_ptr() as usize;
        // SAFETY: as above.
        unsafe { init(base as *mut u8, &hdr(), b"c") };
        let _keep = Arc::new(());
        let w: std::vec::Vec<_> = (0..2)
            .map(|t| {
                thread::spawn(move || {
                    for i in 0..3000i32 {
                        // dataspace and blend mode are always written as (v, v) pairs by one writer at a time through crop:
                        // a crop write is 2 rects that must stay equal to each other
                        let v = i * 2 + t;
                        // SAFETY: the page outlives the threads (joined below).
                        unsafe { write_mutable(base as *mut u8, Update::Crop(&[[v, v, v, v], [v, v, v, v]])) };
                    }
                })
            })
            .collect();
        let r = thread::spawn(move || {
            for _ in 0..3000 {
                // SAFETY: as above.
                let m = unsafe { read_mutable(base as *const u8) };
                assert_eq!(m.crop[0], m.crop[1], "torn read");
            }
        });
        for t in w {
            t.join().unwrap();
        }
        r.join().unwrap();
        drop(p);
    }
}
