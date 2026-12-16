//! Fences, native handles and `GraphicBuffer` on the wire, and the gralloc private-handle
//! contracts the host side reads.
//!
//! * `Fence` (`libs/ui/Fence.cpp: Fence::flatten/unflatten`, lines 1-80 of the tail of the file):
//!   payload = one `uint32` fd count (0 or 1), carried through `Parcel::write(Flattenable)` as
//!   `[int32 4][int32 fd_count][u32 fd_count][fd flat object if 1]`.
//! * `GraphicBuffer` (`libs/ui/GraphicBuffer.cpp:456-620`): payload = 13 words
//!   `'GB01', width, height, stride, format, layerCount, usage_lo, id_hi, id_lo, generation,
//!   numFds, numInts, usage_hi` followed by `numInts` private ints; the `numFds` fds follow the
//!   payload as flat binder objects (`Parcel.cpp:1887 Parcel::write(FlattenableHelperInterface)`).
//! * `native_handle` (sideband streams): `Parcel::writeNativeHandle`: `int32 numFds, int32 numInts`,
//!   the fds as objects, then the ints (`Parcel.cpp: writeNativeHandle`; used by the sideband
//!   stream of `layer_state_t`, which we reject anyway).

use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::sync::Arc;

use rbbinder::status::*;
use std::result::Result;
use rbbinder::{PResult, Parcel};

use crate::wire::ParcelExt;

/// A sync fence (`android::Fence`). `None` is `Fence::NO_FENCE` (fd -1): already signaled.
#[derive(Clone, Debug, Default)]
pub struct Fence(pub Option<Arc<OwnedFd>>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FenceStatus {
    /// `NO_FENCE` or a signaled sync file.
    Signaled,
    Unsignaled,
    /// The fd reports an error (POLLERR) or poll failed: treat as signaled so nothing blocks forever.
    Invalid,
}

impl Fence {
    pub const NO_FENCE: Fence = Fence(None);
    pub fn new(fd: OwnedFd) -> Fence {
        Fence(Some(Arc::new(fd)))
    }
    pub fn is_valid(&self) -> bool {
        self.0.is_some()
    }
    pub fn raw_fd(&self) -> Option<i32> {
        self.0.as_ref().map(|f| f.as_raw_fd())
    }
    /// `Fence::getStatus`: a sync file is readable (`POLLIN`) once signaled.
    pub fn poll_status(&self) -> FenceStatus {
        let Some(fd) = &self.0 else { return FenceStatus::Signaled };
        let mut p = libc::pollfd { fd: fd.as_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: a valid pollfd, one entry, zero timeout.
        let r = unsafe { libc::poll(&mut p, 1, 0) };
        if r < 0 {
            FenceStatus::Invalid
        } else if r == 0 {
            FenceStatus::Unsignaled
        } else if p.revents & libc::POLLIN != 0 {
            FenceStatus::Signaled
        } else {
            FenceStatus::Invalid
        }
    }
    /// A dup of the fd (for effects that need their own handle).
    pub fn dup(&self) -> Fence {
        match &self.0 {
            None => Fence(None),
            Some(f) => Fence(f.try_clone().ok().map(Arc::new)),
        }
    }
}

impl PartialEq for Fence {
    fn eq(&self, other: &Fence) -> bool {
        self.raw_fd() == other.raw_fd()
    }
}

/// `Parcel::write(const Fence&)`.
pub fn write_fence(p: &mut Parcel, f: &Fence) -> PResult<()> {
    let n = f.is_valid() as u32;
    p.write_i32(4);
    p.write_i32(n as i32);
    p.write_u32(n);
    if let Some(fd) = &f.0 {
        p.write_file_descriptor(fd.as_fd())?;
    }
    Ok(())
}

/// `Parcel::read(Fence&)`.
pub fn read_fence(p: &mut Parcel) -> PResult<Fence> {
    let (payload, fds) = read_flattenable(p)?;
    if payload.len() < 4 {
        return Err(NO_MEMORY);
    }
    let n = u32::from_le_bytes(payload[..4].try_into().unwrap());
    if n > 1 {
        return Err(BAD_VALUE);
    }
    if (n as usize) > fds.len() {
        return Err(NO_MEMORY);
    }
    Ok(match fds.into_iter().next() {
        Some(fd) if n == 1 => Fence::new(fd),
        _ => Fence::NO_FENCE,
    })
}

/// Maximum fds of one flattenable (`Parcel.cpp:114 kMaxFds`).
pub const MAX_FDS: usize = 1024;

/// The generic part of `Parcel::read(Flattenable)`: `int32 len`, `int32 fd_count`, the payload
/// padded to 4, then the fds.
pub fn read_flattenable(p: &mut Parcel) -> PResult<(Vec<u8>, Vec<OwnedFd>)> {
    let len = p.read_i32()?;
    let fd_count = p.read_i32()?;
    if len < 0 || fd_count < 0 || fd_count as usize > MAX_FDS {
        return Err(BAD_VALUE);
    }
    let payload = p.read_raw(len as usize)?;
    let mut fds = Vec::new();
    for _ in 0..fd_count {
        fds.push(p.read_file_descriptor()?);
    }
    Ok((payload, fds))
}

/// `native_handle_t` contents: fds then ints.
#[derive(Clone, Debug, Default)]
pub struct NativeHandle {
    pub fds: Vec<Arc<OwnedFd>>,
    pub ints: Vec<i32>,
}

/// `android::GraphicBuffer` as far as the protocol is concerned. `handle == None` is a buffer
/// without a native handle (what `unflatten` makes of `numFds == 0 && numInts == 0`).
#[derive(Clone, Debug, Default)]
pub struct GraphicBuffer {
    pub width: i32,
    pub height: i32,
    /// Pixels per row.
    pub stride: i32,
    /// `PIXEL_FORMAT_*` / `AHARDWAREBUFFER_FORMAT_*`.
    pub format: i32,
    pub layer_count: u32,
    /// 64 bit `AHARDWAREBUFFER_USAGE_*` (`GRALLOC_USAGE_*` low bits).
    pub usage: u64,
    /// `GraphicBuffer::getId()`: (pid << 32 | counter) made by the allocating process.
    pub id: u64,
    pub generation: u32,
    pub handle: Option<NativeHandle>,
}

/// `'GB01'` (`GraphicBuffer.cpp:469`), a multi-character literal: 'G' is the most significant byte.
pub const GB01: i32 = 0x4742_3031;
/// `'GBFR'`: the older 12 word version (32 bit usage).
pub const GBFR: i32 = 0x4742_4652;

impl GraphicBuffer {
    /// `GraphicBuffer::flatten` + `Parcel::write(Flattenable)`.
    pub fn write(&self, p: &mut Parcel) -> PResult<()> {
        let (nfd, nint) = match &self.handle {
            Some(h) => (h.fds.len(), h.ints.len()),
            None => (0, 0),
        };
        let words = 13 + nint;
        p.write_i32((words * 4) as i32);
        p.write_i32(nfd as i32);
        p.write_i32(GB01);
        p.write_i32(self.width);
        p.write_i32(self.height);
        p.write_i32(self.stride);
        p.write_i32(self.format);
        p.write_i32(self.layer_count as i32);
        p.write_i32(self.usage as u32 as i32);
        p.write_i32((self.id >> 32) as i32);
        p.write_i32((self.id & 0xFFFF_FFFF) as i32);
        p.write_i32(self.generation as i32);
        p.write_i32(nfd as i32);
        p.write_i32(nint as i32);
        p.write_i32((self.usage >> 32) as i32);
        if let Some(h) = &self.handle {
            for i in &h.ints {
                p.write_i32(*i);
            }
            for fd in &h.fds {
                p.write_file_descriptor(fd.as_fd())?;
            }
        }
        Ok(())
    }

    /// `Parcel::read(Flattenable)` + `GraphicBuffer::unflatten` (without the gralloc import,
    /// which Rubisco's server does through [`GrallocLayout`]).
    pub fn read(p: &mut Parcel) -> PResult<GraphicBuffer> {
        let (payload, fds) = read_flattenable(p)?;
        if payload.len() < 4 {
            return Err(NO_MEMORY);
        }
        let word = |i: usize| -> i32 {
            i32::from_le_bytes(payload[i * 4..i * 4 + 4].try_into().unwrap())
        };
        let magic = word(0);
        let flatten_words = match magic {
            GB01 => 13,
            GBFR => 12,
            _ => return Err(BAD_TYPE),
        };
        if payload.len() < 12 * 4 {
            return Err(NO_MEMORY);
        }
        let num_fds = word(10);
        let num_ints = word(11);
        const MAX_NUMBER: i32 = 4096;
        if num_fds < 0 || num_ints < 0 || num_fds >= MAX_NUMBER || num_ints >= MAX_NUMBER - flatten_words as i32 {
            return Err(BAD_VALUE);
        }
        let (num_fds, num_ints) = (num_fds as usize, num_ints as usize);
        if payload.len() < (flatten_words + num_ints) * 4 {
            return Err(NO_MEMORY);
        }
        if fds.len() < num_fds {
            return Err(NO_MEMORY);
        }
        let mut gb = GraphicBuffer {
            id: ((word(7) as u32 as u64) << 32) | word(8) as u32 as u64,
            generation: word(9) as u32,
            ..Default::default()
        };
        if num_fds != 0 || num_ints != 0 {
            gb.width = word(1);
            gb.height = word(2);
            gb.stride = word(3);
            gb.format = word(4);
            gb.layer_count = word(5) as u32;
            gb.usage = if flatten_words == 13 {
                ((word(12) as u32 as u64) << 32) | word(6) as u32 as u64
            } else {
                word(6) as u32 as u64
            };
            gb.handle = Some(NativeHandle {
                fds: fds.into_iter().take(num_fds).map(Arc::new).collect(),
                ints: (0..num_ints).map(|i| word(flatten_words + i)).collect(),
            });
        }
        Ok(gb)
    }
}

/// `Parcel::writeNativeHandle` / `readNativeHandle` (sideband streams).
pub fn read_native_handle(p: &mut Parcel) -> PResult<NativeHandle> {
    let num_fds = p.read_i32()?;
    let num_ints = p.read_i32()?;
    if num_fds < 0 || num_ints < 0 || num_fds > 1024 || num_ints > 1024 {
        return Err(BAD_VALUE);
    }
    let mut fds = Vec::new();
    for _ in 0..num_fds {
        fds.push(Arc::new(p.read_file_descriptor()?));
    }
    let mut ints = Vec::new();
    for _ in 0..num_ints {
        ints.push(p.read_i32()?);
    }
    Ok(NativeHandle { fds, ints })
}

pub fn write_native_handle(p: &mut Parcel, h: &NativeHandle) -> PResult<()> {
    p.write_i32(h.fds.len() as i32);
    p.write_i32(h.ints.len() as i32);
    for fd in &h.fds {
        p.write_file_descriptor(fd.as_fd())?;
    }
    for i in &h.ints {
        p.write_i32(*i);
    }
    Ok(())
}

// ---- gralloc private handle contracts -------------------------------------------------------

/// What the compositor needs to import a buffer as a dmabuf (`zwp_linux_dmabuf` /
/// `EGL_EXT_image_dma_buf_import_modifiers` style).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DmabufDesc {
    pub width: u32,
    pub height: u32,
    pub drm_fourcc: u32,
    pub modifier: u64,
    pub planes: Vec<DmabufPlane>,
    /// The gralloc's own unique buffer id (0 if the layout has none).
    pub gralloc_id: u64,
    pub protected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DmabufPlane {
    /// Index into the native handle's fds.
    pub fd_index: usize,
    pub offset: u32,
    /// Bytes per row.
    pub stride: u32,
    /// Size of the backing object (informational).
    pub size: u32,
}

/// Interprets the "private" fds and ints of a `native_handle` for one gralloc implementation.
pub trait GrallocLayout: Send + Sync {
    fn name(&self) -> &'static str;
    /// `gb.handle` is `Some`. Must not panic on hostile input.
    fn parse(&self, gb: &GraphicBuffer) -> Result<DmabufDesc, String>;
}

/// Rubisco's own gralloc: `rubisco_gralloc_handle_v1`, the contract of this crate
/// (documented in `docs/core/rbsf.md`). All ints are 32 bit.
///
/// ```text
/// numFds  = num_planes (1..=4); fd i is the dmabuf of plane i (planes of one BO repeat a dup)
/// numInts = 24
///  [0]  magic            0x52424742 ("RBGB")
///  [1]  version          1
///  [2]  drm_fourcc       DRM_FORMAT_*
///  [3]  num_planes       1..=4, == numFds
///  [4..8)   stride[4]    bytes per row of each plane
///  [8..12)  offset[4]    byte offset of each plane inside its dmabuf
///  [12..16) size[4]      byte size of each plane's dmabuf
///  [16] modifier_lo      DRM format modifier, low 32 bits
///  [17] modifier_hi      high 32 bits
///  [18] pixel_stride     pixels per row (== GraphicBuffer.stride)
///  [19] hal_format       HAL_PIXEL_FORMAT_* (== GraphicBuffer.format)
///  [20] usage_lo         low 32 bits of the allocation usage (informational)
///  [21] flags            bit0: protected; others 0
///  [22] buffer_id_lo     gralloc-wide unique buffer id (64 bit, so the host can key its caches)
///  [23] buffer_id_hi
/// ```
pub struct RubiscoGralloc;

pub const RB_GRALLOC_MAGIC: i32 = 0x5242_4742;
pub const RB_GRALLOC_INTS: usize = 24;

impl RubiscoGralloc {
    /// Builds the ints for a handle (what the gralloc HAL does); used by tests and by test clients.
    pub fn make_ints(
        drm_fourcc: u32,
        planes: &[(u32, u32, u32)], // (stride, offset, size)
        modifier: u64,
        pixel_stride: i32,
        hal_format: i32,
        usage: u64,
        protected: bool,
        buffer_id: u64,
    ) -> Vec<i32> {
        let mut v = vec![0i32; RB_GRALLOC_INTS];
        v[0] = RB_GRALLOC_MAGIC;
        v[1] = 1;
        v[2] = drm_fourcc as i32;
        v[3] = planes.len() as i32;
        for (i, (stride, offset, size)) in planes.iter().take(4).enumerate() {
            v[4 + i] = *stride as i32;
            v[8 + i] = *offset as i32;
            v[12 + i] = *size as i32;
        }
        v[16] = modifier as u32 as i32;
        v[17] = (modifier >> 32) as i32;
        v[18] = pixel_stride;
        v[19] = hal_format;
        v[20] = usage as u32 as i32;
        v[21] = protected as i32;
        v[22] = buffer_id as u32 as i32;
        v[23] = (buffer_id >> 32) as i32;
        v
    }
}

impl GrallocLayout for RubiscoGralloc {
    fn name(&self) -> &'static str {
        "rubisco_gralloc_handle_v1"
    }
    fn parse(&self, gb: &GraphicBuffer) -> Result<DmabufDesc, String> {
        let h = gb.handle.as_ref().ok_or("no native handle")?;
        if h.ints.len() != RB_GRALLOC_INTS {
            return Err(format!("expected {RB_GRALLOC_INTS} ints, got {}", h.ints.len()));
        }
        let i = &h.ints;
        if i[0] != RB_GRALLOC_MAGIC {
            return Err(format!("bad magic {:#x}", i[0]));
        }
        if i[1] != 1 {
            return Err(format!("unsupported version {}", i[1]));
        }
        let np = i[3];
        if !(1..=4).contains(&np) || np as usize != h.fds.len() {
            return Err(format!("num_planes {np} does not match {} fds", h.fds.len()));
        }
        if gb.width <= 0 || gb.height <= 0 {
            return Err("empty buffer".into());
        }
        let planes = (0..np as usize)
            .map(|p| DmabufPlane {
                fd_index: p,
                stride: i[4 + p] as u32,
                offset: i[8 + p] as u32,
                size: i[12 + p] as u32,
            })
            .collect::<Vec<_>>();
        if planes.iter().any(|p| p.stride == 0) {
            return Err("plane with zero stride".into());
        }
        Ok(DmabufDesc {
            width: gb.width as u32,
            height: gb.height as u32,
            drm_fourcc: i[2] as u32,
            modifier: (i[16] as u32 as u64) | ((i[17] as u32 as u64) << 32),
            planes,
            gralloc_id: (i[22] as u32 as u64) | ((i[23] as u32 as u64) << 32),
            protected: i[21] & 1 != 0,
        })
    }
}

/// minigbm's `cros_gralloc_handle` (external/minigbm/cros_gralloc/cros_gralloc_handle.h), the
/// gralloc of the stock Android emulator images and of Waydroid. UNVERIFIED: the header is not
/// in the checked-out source; the layout below is from memory of the struct
///
/// ```text
/// native_handle_t base;                // numFds = num_planes (+1 with a reserved region)
/// int32_t  fds[DRV_MAX_PLANES + 1];    // DRV_MAX_PLANES = 4; the used ones are the native fds,
///                                      // the unused slots are the first transport ints
/// uint32_t strides[4]; offsets[4]; sizes[4];
/// uint32_t id, width, height, format /*DRM*/, tiling;
/// uint64_t format_modifier, use_flags;
/// uint32_t magic /*0xABCDDCBA*/, pixel_stride;
/// int32_t  droid_format, usage;
/// uint32_t num_planes;
/// uint64_t reserved_region_size, total_size;
/// uint32_t name_offset;
/// ```
///
/// so `ints` = (5 - numFds) unused fd slots, then the fields above (u64 fields as 2 ints, low
/// first). Parsing accepts only a handle whose magic matches.
pub struct CrosGralloc;

pub const CROS_GRALLOC_MAGIC: u32 = 0xABCD_DCBA;

impl GrallocLayout for CrosGralloc {
    fn name(&self) -> &'static str {
        "cros_gralloc_handle (minigbm, UNVERIFIED)"
    }
    fn parse(&self, gb: &GraphicBuffer) -> Result<DmabufDesc, String> {
        let h = gb.handle.as_ref().ok_or("no native handle")?;
        let nfd = h.fds.len();
        if nfd == 0 || nfd > 5 {
            return Err(format!("{nfd} fds"));
        }
        let skip = 5 - nfd;
        let i = &h.ints;
        // strides 4 + offsets 4 + sizes 4 + id,width,height,format,tiling 5 + modifier 2 +
        // use_flags 2 + magic,pixel_stride 2 + droid_format, usage 2 + num_planes 1 + reserved 2
        // + total 2 + name_offset 1
        let need = skip + 12 + 5 + 2 + 2 + 2 + 2 + 1 + 2 + 2 + 1;
        if i.len() < need {
            return Err(format!("{} ints, need {need}", i.len()));
        }
        let b = &i[skip..];
        let u = |k: usize| b[k] as u32;
        let u64_at = |k: usize| (b[k] as u32 as u64) | ((b[k + 1] as u32 as u64) << 32);
        let (strides, offsets, sizes) = (0usize, 4usize, 8usize);
        let (id, width, height, format) = (12usize, 13usize, 14usize, 15usize);
        let modifier = 17usize;
        let magic = 21usize;
        let num_planes = 25usize;
        if u(magic) != CROS_GRALLOC_MAGIC {
            return Err(format!("bad magic {:#x}", u(magic)));
        }
        let np = u(num_planes) as usize;
        if np == 0 || np > 4 || np > nfd {
            return Err(format!("num_planes {np}"));
        }
        Ok(DmabufDesc {
            width: u(width),
            height: u(height),
            drm_fourcc: u(format),
            modifier: u64_at(modifier),
            planes: (0..np)
                .map(|p| DmabufPlane {
                    fd_index: p,
                    stride: u(strides + p),
                    offset: u(offsets + p),
                    size: u(sizes + p),
                })
                .collect(),
            gralloc_id: u(id) as u64,
            protected: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::FromRawFd;

    fn dummy_fd() -> OwnedFd {
        let mut fds = [0i32; 2];
        // SAFETY: pipe(2) fills two descriptors.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: both are fresh.
        unsafe {
            libc::close(fds[1]);
            OwnedFd::from_raw_fd(fds[0])
        }
    }

    pub fn sample_buffer() -> GraphicBuffer {
        GraphicBuffer {
            width: 64,
            height: 32,
            stride: 64,
            format: 1,
            layer_count: 1,
            usage: 0x1_0000_0933,
            id: 0x0000_1234_0000_0007,
            generation: 3,
            handle: Some(NativeHandle {
                fds: vec![Arc::new(dummy_fd())],
                ints: RubiscoGralloc::make_ints(
                    u32::from_le_bytes(*b"AB24"),
                    &[(256, 0, 8192)],
                    0,
                    64,
                    1,
                    0x933,
                    false,
                    0xAABB_CCDD_0000_0001,
                ),
            }),
        }
    }

    #[test]
    fn no_fence_wire_bytes() {
        // Fence.cpp: getFlattenedSize() == 4, fd count 0: Parcel adds [len][fd_count].
        let mut p = Parcel::new();
        write_fence(&mut p, &Fence::NO_FENCE).unwrap();
        assert_eq!(p.data(), &[4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        p.rewind();
        assert!(!read_fence(&mut p).unwrap().is_valid());
    }

    #[test]
    fn fence_with_fd_roundtrip() {
        let mut p = Parcel::new();
        write_fence(&mut p, &Fence::new(dummy_fd())).unwrap();
        assert_eq!(&p.data()[..12], &[4, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0]);
        assert!(p.has_file_descriptors());
        p.rewind();
        assert!(read_fence(&mut p).unwrap().is_valid());
    }

    #[test]
    fn fence_with_two_fds_is_rejected() {
        let mut p = Parcel::new();
        p.write_i32(4);
        p.write_i32(0);
        p.write_u32(2);
        p.rewind();
        assert_eq!(read_fence(&mut p).unwrap_err(), BAD_VALUE);
    }

    #[test]
    fn graphic_buffer_golden_layout() {
        // GraphicBuffer.cpp:464-500: 13 words, then numInts ints, fds after the payload.
        let gb = sample_buffer();
        let mut p = Parcel::new();
        gb.write(&mut p).unwrap();
        let d = p.data();
        let w = |i: usize| i32::from_le_bytes(d[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!(w(0), (13 + 24) * 4, "flattened size in bytes");
        assert_eq!(w(1), 1, "fd count");
        assert_eq!(w(2), 0x4742_3031, "'GB01'");
        assert_eq!(&d[8..12], b"10BG", "little endian of the multi char literal");
        assert_eq!(w(3), 64);
        assert_eq!(w(4), 32);
        assert_eq!(w(5), 64);
        assert_eq!(w(6), 1);
        assert_eq!(w(7), 1); // layerCount
        assert_eq!(w(8), 0x933); // usage low
        assert_eq!(w(9), 0x1234); // id high
        assert_eq!(w(10), 7); // id low
        assert_eq!(w(11), 3); // generation
        assert_eq!(w(12), 1); // numFds
        assert_eq!(w(13), 24); // numInts
        assert_eq!(w(14), 1); // usage high
        assert_eq!(w(15), RB_GRALLOC_MAGIC);
    }

    #[test]
    fn graphic_buffer_roundtrip_and_gralloc_parse() {
        let gb = sample_buffer();
        let mut p = Parcel::new();
        gb.write(&mut p).unwrap();
        p.rewind();
        let r = GraphicBuffer::read(&mut p).unwrap();
        assert_eq!((r.width, r.height, r.stride, r.format), (64, 32, 64, 1));
        assert_eq!(r.usage, 0x1_0000_0933);
        assert_eq!(r.id, 0x0000_1234_0000_0007);
        assert_eq!(r.generation, 3);
        let h = r.handle.as_ref().unwrap();
        assert_eq!((h.fds.len(), h.ints.len()), (1, 24));
        let d = RubiscoGralloc.parse(&r).unwrap();
        assert_eq!(d.drm_fourcc, u32::from_le_bytes(*b"AB24"));
        assert_eq!(d.planes, vec![DmabufPlane { fd_index: 0, offset: 0, stride: 256, size: 8192 }]);
        assert_eq!(d.gralloc_id, 0xAABB_CCDD_0000_0001);
        assert_eq!(d.modifier, 0);
    }

    #[test]
    fn graphic_buffer_old_gbfr_and_bad_magic() {
        // 'GBFR': 12 words, 32 bit usage.
        let mut p = Parcel::new();
        p.write_i32(12 * 4);
        p.write_i32(0);
        for v in [GBFR, 10, 20, 10, 1, 1, 0x33, 0, 5, 0, 0, 1] {
            p.write_i32(v);
        }
        // numFds 0, numInts 1 but we gave 12 words only: need 13.
        p.rewind();
        assert_eq!(GraphicBuffer::read(&mut p).unwrap_err(), NO_MEMORY);

        let mut p = Parcel::new();
        p.write_i32(12 * 4);
        p.write_i32(0);
        for v in [0x1234, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0] {
            p.write_i32(v);
        }
        p.rewind();
        assert_eq!(GraphicBuffer::read(&mut p).unwrap_err(), BAD_TYPE);
    }

    #[test]
    fn empty_graphic_buffer_has_no_handle() {
        let gb = GraphicBuffer { id: 9, ..Default::default() };
        let mut p = Parcel::new();
        gb.write(&mut p).unwrap();
        assert_eq!(p.data_size(), 8 + 13 * 4);
        p.rewind();
        let r = GraphicBuffer::read(&mut p).unwrap();
        assert!(r.handle.is_none());
        assert_eq!(r.id, 9);
    }

    #[test]
    fn hostile_graphic_buffer_counts() {
        let mut p = Parcel::new();
        p.write_i32(13 * 4);
        p.write_i32(0);
        for v in [GB01, 1, 1, 1, 1, 1, 0, 0, 0, 0, 100000, 100000, 0] {
            p.write_i32(v);
        }
        p.rewind();
        assert_eq!(GraphicBuffer::read(&mut p).unwrap_err(), BAD_VALUE);
    }

    #[test]
    fn gralloc_parse_rejects_garbage() {
        let mut gb = sample_buffer();
        gb.handle.as_mut().unwrap().ints[0] = 0;
        assert!(RubiscoGralloc.parse(&gb).is_err());
        let mut gb = sample_buffer();
        gb.handle.as_mut().unwrap().ints.truncate(5);
        assert!(RubiscoGralloc.parse(&gb).is_err());
        let mut gb = sample_buffer();
        gb.handle.as_mut().unwrap().ints[3] = 3; // planes != fds
        assert!(RubiscoGralloc.parse(&gb).is_err());
        let gb = GraphicBuffer::default();
        assert!(RubiscoGralloc.parse(&gb).is_err());
        assert!(CrosGralloc.parse(&gb).is_err());
    }

    #[test]
    fn cros_gralloc_parses_a_synthetic_handle() {
        // Self-consistency only (the layout is UNVERIFIED): 1 fd -> 4 unused slots first.
        let mut ints = vec![-1; 4];
        ints.extend([512, 0, 0, 0]); // strides
        ints.extend([0, 0, 0, 0]); // offsets
        ints.extend([4096, 0, 0, 0]); // sizes
        ints.extend([77, 128, 8, 0x34324258, 0]); // id,w,h,format,tiling
        ints.extend([0, 0]); // modifier
        ints.extend([0, 0]); // use_flags
        ints.extend([CROS_GRALLOC_MAGIC as i32, 128]);
        ints.extend([1, 0x933]);
        ints.push(1); // num_planes
        ints.extend([0, 0]);
        ints.extend([4096, 0]);
        ints.push(0);
        let gb = GraphicBuffer {
            width: 128,
            height: 8,
            handle: Some(NativeHandle { fds: vec![Arc::new(dummy_fd())], ints }),
            ..Default::default()
        };
        let d = CrosGralloc.parse(&gb).unwrap();
        assert_eq!((d.width, d.height, d.drm_fourcc), (128, 8, 0x34324258));
        assert_eq!(d.planes[0].stride, 512);
        assert_eq!(d.gralloc_id, 77);
    }

    #[test]
    fn fence_status_of_a_pipe() {
        let mut fds = [0i32; 2];
        // SAFETY: pipe(2).
        unsafe { libc::pipe(fds.as_mut_ptr()) };
        // SAFETY: fresh descriptors.
        let (r, w) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        let f = Fence::new(r);
        assert_eq!(f.poll_status(), FenceStatus::Unsignaled);
        // SAFETY: writing one byte to our pipe.
        unsafe { libc::write(w.as_raw_fd(), b"x".as_ptr().cast(), 1) };
        assert_eq!(f.poll_status(), FenceStatus::Signaled);
        assert_eq!(Fence::NO_FENCE.poll_status(), FenceStatus::Signaled);
    }
}
