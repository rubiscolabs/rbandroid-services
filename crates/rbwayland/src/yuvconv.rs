//! YV12 / I420 / NV12 -> XRGB8888 (or YV12 / I420 -> NV12) for the presenter. The compositor (wlroots) only takes NV12 among the YUV dmabuf formats, so a three-plane buffer (what the
//! software decoders write: HAL_PIXEL_FORMAT_YV12, a layout Android apps see and must keep) is converted on the CPU into a presenter-owned NV12 dma-buf
//! (dma-heap, linear) each time rbsf latches it. Costs about one pass over the picture; it is the fallback path (hardware decoders write NV12).
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

pub const NV12: u32 = 0x3231_564e;
pub const XR24: u32 = 0x3432_5258;
pub const YVU420: u32 = 0x3231_5659;
pub const YUV420: u32 = 0x3231_5559;

struct Mapping {
    ptr: *mut u8,
    len: usize,
}
// SAFETY: a private mapping owned by the Conv (used from the presenter's thread only).
unsafe impl Send for Mapping {}
impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: the pointer/length came from a successful mmap.
        unsafe { libc::munmap(self.ptr.cast(), self.len) };
    }
}

fn map(fd: RawFd, len: usize, prot: i32) -> io::Result<Mapping> {
    // SAFETY: mapping a dma-buf / memfd we hold open.
    let p = unsafe { libc::mmap(std::ptr::null_mut(), len, prot, libc::MAP_SHARED, fd, 0) };
    if p == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    Ok(Mapping { ptr: p.cast(), len })
}

#[repr(C)]
struct DmaHeapAlloc {
    len: u64,
    fd: u32,
    fd_flags: u32,
    heap_flags: u64,
}

const DMA_HEAP_IOCTL_ALLOC: libc::c_ulong = 0xC018_4800;
const DMA_BUF_IOCTL_SYNC: libc::c_ulong = 0x4008_6200;
const SYNC_READ: u64 = 1;
const SYNC_WRITE: u64 = 2;
const SYNC_START: u64 = 0;
const SYNC_END: u64 = 4;

fn heap_alloc(len: usize) -> io::Result<OwnedFd> {
    // SAFETY: open + ioctl on the system dma-heap with a properly sized struct; the returned fd is owned right away.
    unsafe {
        let h = libc::open(c"/dev/dma_heap/system".as_ptr(), libc::O_RDWR | libc::O_CLOEXEC);
        if h < 0 {
            return Err(io::Error::last_os_error());
        }
        let heap = OwnedFd::from_raw_fd(h);
        let mut a = DmaHeapAlloc { len: len as u64, fd: 0, fd_flags: (libc::O_RDWR | libc::O_CLOEXEC) as u32, heap_flags: 0 };
        if libc::ioctl(heap.as_raw_fd(), DMA_HEAP_IOCTL_ALLOC as _, &mut a) < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedFd::from_raw_fd(a.fd as i32))
    }
}

fn sync(fd: RawFd, flags: u64) {
    let s = flags;
    // SAFETY: DMA_BUF_IOCTL_SYNC takes a u64 of flags; an error (a memfd, no dma-buf) is harmless.
    unsafe { libc::ioctl(fd, DMA_BUF_IOCTL_SYNC as _, &s) };
}

fn align_up(v: usize, a: usize) -> usize {
    v.div_ceil(a) * a
}

/// What the converted picture is: NV12 (the compositor's own YUV conversion), or XRGB8888 converted here (BT.601 below 720 rows, BT.709 from there).
/// The compositor's flatten pass samples YUV with NO colour conversion today (the presenter-side RGB is the fix that needs no compositor change).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Out {
    Nv12,
    Xrgb,
}

/// One converted buffer: the source mapped read-only, an NV12 / XRGB dma-buf mapped writable.
pub struct Conv {
    src: Mapping,
    src_fd: OwnedFd,
    src_is_dmabuf: bool,
    dst: Mapping,
    pub dst_fd: OwnedFd,
    w: usize,
    h: usize,
    /// (offset, stride) of the source Y, Cb (U) and Cr (V) planes
    y: (usize, usize),
    u: (usize, usize),
    v: (usize, usize),
    pub dst_stride: usize,
    pub dst_uv_offset: usize,
    out: Out,
    /// the source's chroma is one interleaved plane (NV12: Cb Cr pairs in `u`)
    semi: bool,
    bt709: bool,
}

impl Conv {
    /// `planes`: (offset, stride) of Y, Cb, Cr in the source object (the caller orders them by the fourcc: YVU420 has Cr before Cb).
    pub fn new(src_fd: &OwnedFd, src_len: usize, w: usize, h: usize, planes: [(usize, usize); 3], semi: bool, out: Out) -> io::Result<Conv> {
        let src_fd = src_fd.try_clone()?;
        let src_is_dmabuf = std::fs::read_link(format!("/proc/self/fd/{}", src_fd.as_raw_fd())).map(|p| p.to_string_lossy().contains("dmabuf")).unwrap_or(false);
        let src = map(src_fd.as_raw_fd(), src_len, libc::PROT_READ)?;
        let ch = h.div_ceil(2);
        let (dst_stride, uv, total) = match out {
            Out::Nv12 => {
                let st = align_up(w, 64);
                let uv = align_up(st * h, 64);
                (st, uv, align_up(uv + st * ch, 4096))
            }
            Out::Xrgb => {
                let st = align_up(w * 4, 256);
                (st, 0, align_up(st * h, 4096))
            }
        };
        let dst_fd = heap_alloc(total)?;
        let dst = map(dst_fd.as_raw_fd(), total, libc::PROT_READ | libc::PROT_WRITE)?;
        Ok(Conv { src, src_fd, src_is_dmabuf, dst, dst_fd, w, h, y: planes[0], u: planes[1], v: planes[2], dst_stride, dst_uv_offset: uv, out, semi, bt709: h >= 720 })
    }

    /// Converts the source picture as it is now.
    pub fn convert(&self) {
        if self.src_is_dmabuf {
            sync(self.src_fd.as_raw_fd(), SYNC_START | SYNC_READ);
        }
        sync(self.dst_fd.as_raw_fd(), SYNC_START | SYNC_WRITE);
        let (sp, dp) = (self.src.ptr, self.dst.ptr);
        let cw = self.w.div_ceil(2);
        let ch = self.h.div_ceil(2);
        if self.out == Out::Xrgb {
            self.to_rgb(sp, dp, cw, ch);
            sync(self.dst_fd.as_raw_fd(), SYNC_END | SYNC_WRITE);
            if self.src_is_dmabuf {
                sync(self.src_fd.as_raw_fd(), SYNC_END | SYNC_READ);
            }
            return;
        }
        for r in 0..self.h {
            // bounds: a source smaller than its plane layout says would be a gralloc bug; never read past the mapping
            let so = self.y.0 + r * self.y.1;
            if so + self.w > self.src.len {
                break;
            }
            // SAFETY: so + w <= the mapping's length, dst rows are inside the dst mapping (stride * h <= uv offset), the two mappings do not overlap.
            unsafe { std::ptr::copy_nonoverlapping(sp.add(so), dp.add(r * self.dst_stride), self.w) };
        }
        for r in 0..ch {
            let uo = self.u.0 + r * self.u.1;
            let vo = self.v.0 + r * self.v.1;
            if uo + cw > self.src.len || vo + cw > self.src.len {
                break;
            }
            // SAFETY: as above for the chroma rows; the destination row has 2 * cw <= dst_stride + 1 bytes
            let (us, vs, dr) = unsafe {
                (std::slice::from_raw_parts(sp.add(uo), cw), std::slice::from_raw_parts(sp.add(vo), cw), std::slice::from_raw_parts_mut(dp.add(self.dst_uv_offset + r * self.dst_stride), (2 * cw).min(self.dst_stride)))
            };
            for x in 0..cw.min(dr.len() / 2) {
                dr[2 * x] = us[x];
                dr[2 * x + 1] = vs[x];
            }
        }
        sync(self.dst_fd.as_raw_fd(), SYNC_END | SYNC_WRITE);
        if self.src_is_dmabuf {
            sync(self.src_fd.as_raw_fd(), SYNC_END | SYNC_READ);
        }
    }
}

impl Conv {
    fn to_rgb(&self, sp: *mut u8, dp: *mut u8, cw: usize, ch: usize) {
        // limited-range YCbCr -> RGB in 8.8 fixed point
        let (kr, kgb, kgr, kb) = if self.bt709 { (459i32, 55i32, 136i32, 541i32) } else { (409, 100, 208, 516) };
        for r in 0..self.h {
            let yo = self.y.0 + r * self.y.1;
            let cr_row = r / 2;
            if yo + self.w > self.src.len || cr_row >= ch {
                break;
            }
            let (uo, vo) = (self.u.0 + cr_row * self.u.1, self.v.0 + cr_row * self.v.1);
            let need = if self.semi { uo + 2 * cw } else { uo.max(vo) + cw };
            if need > self.src.len {
                break;
            }
            // SAFETY: the rows read are inside the source mapping (checked above), the destination row is `w * 4 <= dst_stride` bytes inside the dst mapping.
            unsafe {
                let ys = std::slice::from_raw_parts(sp.add(yo), self.w);
                let out = std::slice::from_raw_parts_mut(dp.add(r * self.dst_stride), self.w * 4);
                for x in 0..self.w {
                    let cx = x / 2;
                    let (cb, cr) = if self.semi { (*sp.add(uo + 2 * cx) as i32, *sp.add(uo + 2 * cx + 1) as i32) } else { (*sp.add(uo + cx) as i32, *sp.add(vo + cx) as i32) };
                    let y = (ys[x] as i32 - 16).max(0) * 298;
                    let (cb, cr) = (cb - 128, cr - 128);
                    let rr = (y + kr * cr + 128) >> 8;
                    let gg = (y - kgb * cb - kgr * cr + 128) >> 8;
                    let bb = (y + kb * cb + 128) >> 8;
                    let o = &mut out[4 * x..4 * x + 4];
                    o[0] = bb.clamp(0, 255) as u8;
                    o[1] = gg.clamp(0, 255) as u8;
                    o[2] = rr.clamp(0, 255) as u8;
                    o[3] = 255;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn align() {
        assert_eq!(align_up(1280, 64), 1280);
        assert_eq!(align_up(854, 64), 896);
    }
}
