//! Pixel formats: the table of what the Rubisco gralloc can allocate and the exact memory layout of each
//! (planes, strides, offsets, DRM fourcc, plane components for `PLANE_LAYOUTS`).
//!
//! Pure and `no_std`: this file is compiled into the allocator service AND into the bionic mapper library
//! (`mapper/`), so both sides compute the same layout from `(width, height, format)` and the mapper can
//! cross-check a received handle against it.
//!
//! Format numbers are `android.hardware.graphics.common.PixelFormat` (AIDL; same values as `HAL_PIXEL_FORMAT_*`).
//! Layout rules (all linear, no tiling, no compression):
//!
//! * packed formats: `pixel_stride = align_up(width, 256 / gcd(bytes_per_pixel, 256))`, byte stride = `pixel_stride * bpp`
//!   (so every row starts on a 256 byte boundary and `GraphicBuffer.stride` is an exact number of pixels). 256, not 64: a GPU that
//!   imports the buffer as a LINEAR image needs its pitch aligned (AMD GFX9+: 256 bytes; radv refuses an explicit plane layout otherwise,
//!   which made every Skia-Vulkan `WrapAndroidHardwareBuffer` fail); it costs at most 252 bytes per row;
//! * `YCBCR_420_888` (flexible) is allocated as NV12; `YCRCB_420_SP` NV21; `YCBCR_422_SP` NV16; `YV12` follows the
//!   Android YV12 rule (`ystride = align(w,16)`, `cstride = align(ystride/2,16)`, Y then Cr then Cb);
//! * every plane offset is a multiple of 64 (16 for YV12, whose planes must be contiguous by the Android rule); the pixel
//!   area is padded to 4096 and followed by the metadata page.

/// `android.hardware.graphics.common.PixelFormat`
pub mod hal {
    pub const UNSPECIFIED: i32 = 0;
    pub const RGBA_8888: i32 = 0x1;
    pub const RGBX_8888: i32 = 0x2;
    pub const RGB_888: i32 = 0x3;
    pub const RGB_565: i32 = 0x4;
    pub const BGRA_8888: i32 = 0x5;
    pub const YCBCR_422_SP: i32 = 0x10;
    pub const YCRCB_420_SP: i32 = 0x11;
    pub const YCBCR_422_I: i32 = 0x14;
    pub const RGBA_FP16: i32 = 0x16;
    pub const RAW16: i32 = 0x20;
    pub const BLOB: i32 = 0x21;
    pub const IMPLEMENTATION_DEFINED: i32 = 0x22;
    pub const YCBCR_420_888: i32 = 0x23;
    pub const RAW_OPAQUE: i32 = 0x24;
    pub const RAW10: i32 = 0x25;
    pub const RAW12: i32 = 0x26;
    pub const RGBA_1010102: i32 = 0x2B;
    pub const Y8: i32 = 0x2020_3859;
    pub const Y16: i32 = 0x2036_3159;
    pub const YV12: i32 = 0x3231_5659;
    pub const DEPTH_16: i32 = 0x30;
    pub const DEPTH_24: i32 = 0x31;
    pub const DEPTH_24_STENCIL_8: i32 = 0x32;
    pub const DEPTH_32F: i32 = 0x33;
    pub const DEPTH_32F_STENCIL_8: i32 = 0x34;
    pub const STENCIL_8: i32 = 0x35;
    pub const YCBCR_P010: i32 = 0x36;
    pub const HSV_888: i32 = 0x37;
    pub const R_8: i32 = 0x38;
    pub const R_16_UINT: i32 = 0x39;
    pub const RG_1616_UINT: i32 = 0x3a;
    pub const YCBCR_P210: i32 = 0x3c;
    pub const BGRA_1010102: i32 = 0x43;
    pub const BGRX_1010102: i32 = 0x44;
}

/// `BufferUsage` bits (AIDL `android.hardware.graphics.common.BufferUsage`).
pub mod usage {
    pub const CPU_READ_MASK: u64 = 0xf;
    pub const CPU_WRITE_MASK: u64 = 0xf << 4;
    pub const GPU_TEXTURE: u64 = 1 << 8;
    pub const GPU_RENDER_TARGET: u64 = 1 << 9;
    pub const COMPOSER_OVERLAY: u64 = 1 << 11;
    pub const COMPOSER_CLIENT_TARGET: u64 = 1 << 12;
    pub const PROTECTED: u64 = 1 << 14;
    pub const COMPOSER_CURSOR: u64 = 1 << 15;
    pub const VIDEO_ENCODER: u64 = 1 << 16;
    pub const CAMERA_OUTPUT: u64 = 1 << 17;
    pub const CAMERA_INPUT: u64 = 1 << 18;
    pub const RENDERSCRIPT: u64 = 1 << 20;
    pub const VIDEO_DECODER: u64 = 1 << 22;
    pub const SENSOR_DIRECT_DATA: u64 = 1 << 23;
    pub const GPU_DATA_BUFFER: u64 = 1 << 24;
    pub const GPU_CUBE_MAP: u64 = 1 << 25;
    pub const GPU_MIPMAP_COMPLETE: u64 = 1 << 26;
    pub const HW_IMAGE_ENCODER: u64 = 1 << 27;
    pub const FRONT_BUFFER: u64 = 1 << 32;
    pub const VENDOR_MASK: u64 = 0xf << 28;
    pub const VENDOR_MASK_HI: u64 = 0xffff << 48;
    /// libui's `kRemovedUsageBits` (Gralloc5.cpp): bits 10 and 13 are still sent by old callers and must be accepted.
    pub const REMOVED_BITS: u64 = (1 << 10) | (1 << 13);

    /// Every bit the AIDL enum defines (the OR of all enumerators, plus libui's removed bits): anything else is refused.
    pub const VALID_BITS: u64 = CPU_READ_MASK
        | CPU_WRITE_MASK
        | GPU_TEXTURE
        | GPU_RENDER_TARGET
        | COMPOSER_OVERLAY
        | COMPOSER_CLIENT_TARGET
        | PROTECTED
        | COMPOSER_CURSOR
        | VIDEO_ENCODER
        | CAMERA_OUTPUT
        | CAMERA_INPUT
        | RENDERSCRIPT
        | VIDEO_DECODER
        | SENSOR_DIRECT_DATA
        | GPU_DATA_BUFFER
        | GPU_CUBE_MAP
        | GPU_MIPMAP_COMPLETE
        | HW_IMAGE_ENCODER
        | FRONT_BUFFER
        | VENDOR_MASK
        | VENDOR_MASK_HI
        | REMOVED_BITS;
}

/// DRM fourcc codes (`include/uapi/drm/drm_fourcc.h`).
pub mod drm {
    pub const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
        (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
    }
    pub const INVALID: u32 = 0;
    pub const R8: u32 = fourcc(b'R', b'8', b' ', b' ');
    pub const R16: u32 = fourcc(b'R', b'1', b'6', b' ');
    pub const RG1616: u32 = fourcc(b'R', b'G', b'3', b'2');
    pub const RGB565: u32 = fourcc(b'R', b'G', b'1', b'6');
    pub const BGR888: u32 = fourcc(b'B', b'G', b'2', b'4');
    pub const ABGR8888: u32 = fourcc(b'A', b'B', b'2', b'4');
    pub const XBGR8888: u32 = fourcc(b'X', b'B', b'2', b'4');
    pub const ARGB8888: u32 = fourcc(b'A', b'R', b'2', b'4');
    pub const ABGR2101010: u32 = fourcc(b'A', b'B', b'3', b'0');
    pub const ARGB2101010: u32 = fourcc(b'A', b'R', b'3', b'0');
    pub const XRGB2101010: u32 = fourcc(b'X', b'R', b'3', b'0');
    pub const ABGR16161616F: u32 = fourcc(b'A', b'B', b'4', b'H');
    pub const NV12: u32 = fourcc(b'N', b'V', b'1', b'2');
    pub const NV21: u32 = fourcc(b'N', b'V', b'2', b'1');
    pub const NV16: u32 = fourcc(b'N', b'V', b'1', b'6');
    pub const YUYV: u32 = fourcc(b'Y', b'U', b'Y', b'V');
    pub const YVU420: u32 = fourcc(b'Y', b'V', b'1', b'2');
    pub const P010: u32 = fourcc(b'P', b'0', b'1', b'0');
    pub const P210: u32 = fourcc(b'P', b'2', b'1', b'0');
    pub const MOD_LINEAR: u64 = 0;
}

/// `PlaneLayoutComponentType` values.
pub mod comp {
    pub const Y: u64 = 1 << 0;
    pub const CB: u64 = 1 << 1;
    pub const CR: u64 = 1 << 2;
    pub const R: u64 = 1 << 10;
    pub const G: u64 = 1 << 11;
    pub const B: u64 = 1 << 12;
    pub const RAW: u64 = 1 << 20;
    pub const A: u64 = 1 << 30;
}

/// `ChromaSiting` values.
pub mod siting {
    pub const NONE: i64 = 0;
    pub const COSITED_HORIZONTAL: i64 = 3;
}

pub const PAGE: u32 = 4096;
/// Largest width/height of a 2D buffer.
pub const MAX_DIM: u32 = 16384;
/// Largest pixel area (and BLOB size): plane sizes travel as `int32` in the handle.
pub const MAX_PIXEL_BYTES: u64 = 1 << 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutError {
    /// `BAD_DESCRIPTOR`: nonsense dimensions.
    BadDescriptor,
    /// `UNSUPPORTED`: a valid request this allocator will never satisfy (format, layers, size).
    Unsupported,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Comp {
    /// `PlaneLayoutComponentType` value.
    pub ty: u64,
    pub off_bits: u32,
    pub size_bits: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlaneInfo {
    /// Byte offset inside the buffer.
    pub offset: u32,
    /// Bytes per row.
    pub stride: u32,
    /// Bytes of the plane (`stride * rows`).
    pub size: u32,
    /// Samples per row / rows of samples (chroma planes: after subsampling).
    pub w: u32,
    pub h: u32,
    pub hsub: u32,
    pub vsub: u32,
    pub incr_bits: u32,
    pub ncomp: u8,
    pub comps: [Comp; 4],
}

impl PlaneInfo {
    pub fn components(&self) -> &[Comp] {
        &self.comps[..self.ncomp as usize]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    /// The concrete format (never `IMPLEMENTATION_DEFINED`).
    pub format: i32,
    pub fourcc: u32,
    pub modifier: u64,
    pub nplanes: u8,
    pub planes: [PlaneInfo; 4],
    /// `GraphicBuffer.stride`: pixels between two consecutive rows of plane 0.
    pub pixel_stride: u32,
    /// Bytes used by the planes (before the page padding).
    pub data_len: u32,
    /// Where the metadata page starts: `align_up(data_len, 4096)`.
    pub meta_offset: u32,
    pub chroma_siting: i64,
}

impl Layout {
    pub fn planes(&self) -> &[PlaneInfo] {
        &self.planes[..self.nplanes as usize]
    }
}

pub const fn align_up(v: u64, a: u64) -> u64 {
    (v + a - 1) / a * a
}

const fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

fn cm(ty: u64, off_bits: u32, size_bits: u32) -> Comp {
    Comp { ty, off_bits, size_bits }
}

/// `IMPLEMENTATION_DEFINED` becomes a concrete format from the usage: camera / encoder consumers get flexible YUV (NV12),
/// everything else RGBX_8888 (what a texture or the compositor wants).
pub fn resolve_format(requested: i32, usage: u64) -> i32 {
    if requested != hal::IMPLEMENTATION_DEFINED {
        return requested;
    }
    let yuv = usage & (usage::VIDEO_ENCODER | usage::CAMERA_OUTPUT | usage::CAMERA_INPUT) != 0 && usage & usage::GPU_RENDER_TARGET == 0;
    if yuv { hal::YCBCR_420_888 } else { hal::RGBX_8888 }
}

/// Packed single-plane formats: (bytes per pixel, fourcc, components) of `fmt`.
fn packed(fmt: i32) -> Option<(u32, u32, [Comp; 4], u8)> {
    let z = Comp::default();
    Some(match fmt {
        hal::RGBA_8888 => (4, drm::ABGR8888, [cm(comp::R, 0, 8), cm(comp::G, 8, 8), cm(comp::B, 16, 8), cm(comp::A, 24, 8)], 4),
        hal::RGBX_8888 => (4, drm::XBGR8888, [cm(comp::R, 0, 8), cm(comp::G, 8, 8), cm(comp::B, 16, 8), z], 3),
        hal::RGB_888 => (3, drm::BGR888, [cm(comp::R, 0, 8), cm(comp::G, 8, 8), cm(comp::B, 16, 8), z], 3),
        hal::RGB_565 => (2, drm::RGB565, [cm(comp::R, 11, 5), cm(comp::G, 5, 6), cm(comp::B, 0, 5), z], 3),
        hal::BGRA_8888 => (4, drm::ARGB8888, [cm(comp::B, 0, 8), cm(comp::G, 8, 8), cm(comp::R, 16, 8), cm(comp::A, 24, 8)], 4),
        hal::RGBA_FP16 => (8, drm::ABGR16161616F, [cm(comp::R, 0, 16), cm(comp::G, 16, 16), cm(comp::B, 32, 16), cm(comp::A, 48, 16)], 4),
        hal::RGBA_1010102 => (4, drm::ABGR2101010, [cm(comp::R, 0, 10), cm(comp::G, 10, 10), cm(comp::B, 20, 10), cm(comp::A, 30, 2)], 4),
        hal::BGRA_1010102 => (4, drm::ARGB2101010, [cm(comp::B, 0, 10), cm(comp::G, 10, 10), cm(comp::R, 20, 10), cm(comp::A, 30, 2)], 4),
        hal::BGRX_1010102 => (4, drm::XRGB2101010, [cm(comp::B, 0, 10), cm(comp::G, 10, 10), cm(comp::R, 20, 10), z], 3),
        hal::R_8 => (1, drm::R8, [cm(comp::R, 0, 8), z, z, z], 1),
        hal::R_16_UINT => (2, drm::R16, [cm(comp::R, 0, 16), z, z, z], 1),
        hal::RG_1616_UINT => (4, drm::RG1616, [cm(comp::R, 0, 16), cm(comp::G, 16, 16), z, z], 2),
        hal::Y8 => (1, drm::R8, [cm(comp::Y, 0, 8), z, z, z], 1),
        hal::Y16 => (2, drm::R16, [cm(comp::Y, 0, 16), z, z, z], 1),
        hal::RAW16 => (2, drm::R16, [cm(comp::RAW, 0, 16), z, z, z], 1),
        hal::HSV_888 => (3, drm::INVALID, [cm(comp::RAW, 0, 24), z, z, z], 1),
        hal::DEPTH_16 => (2, drm::INVALID, [cm(comp::RAW, 0, 16), z, z, z], 1),
        hal::DEPTH_24_STENCIL_8 => (4, drm::INVALID, [cm(comp::RAW, 0, 32), z, z, z], 1),
        hal::DEPTH_32F => (4, drm::INVALID, [cm(comp::RAW, 0, 32), z, z, z], 1),
        hal::DEPTH_32F_STENCIL_8 => (8, drm::INVALID, [cm(comp::RAW, 0, 64), z, z, z], 1),
        hal::STENCIL_8 => (1, drm::INVALID, [cm(comp::RAW, 0, 8), z, z, z], 1),
        hal::YCBCR_422_I => (2, drm::YUYV, [cm(comp::Y, 0, 8), cm(comp::CB, 8, 8), cm(comp::CR, 24, 8), z], 3),
        _ => return None,
    })
}

fn check_dims(w: u32, h: u32) -> Result<(), LayoutError> {
    if w == 0 || h == 0 {
        return Err(LayoutError::BadDescriptor);
    }
    if w > MAX_DIM || h > MAX_DIM {
        return Err(LayoutError::Unsupported);
    }
    Ok(())
}

fn plane(offset: u64, stride: u64, rows: u64, w: u32, h: u32, hsub: u32, vsub: u32, incr_bits: u32, comps: &[Comp]) -> PlaneInfo {
    let mut c = [Comp::default(); 4];
    c[..comps.len()].copy_from_slice(comps);
    PlaneInfo {
        offset: offset as u32,
        stride: stride as u32,
        size: (stride * rows) as u32,
        w,
        h,
        hsub,
        vsub,
        incr_bits,
        ncomp: comps.len() as u8,
        comps: c,
    }
}

/// Semi-planar 4:2:0 / 4:2:2 (`NV12`/`NV21`/`NV16`) with 8 or 16 bit samples.
fn semi_planar(w: u32, h: u32, fmt: i32, fourcc: u32, cr_first: bool, chroma_rows_div: u32, bytes: u32, p010: bool) -> Result<Layout, LayoutError> {
    check_dims(w, h)?;
    let stride = align_up((w as u64) * bytes as u64, 64);
    let cw = w.div_ceil(2);
    let ch = h.div_ceil(chroma_rows_div);
    let ysize = stride * h as u64;
    let coff = align_up(ysize, 64);
    let (ybits, cbits, cb_off, cr_off) = if p010 { (10, 10, 6, 22) } else { (8, 8, 0, 8) };
    let ycomp = cm(comp::Y, if p010 { 6 } else { 0 }, ybits);
    let (c0, c1) = if cr_first {
        (cm(comp::CR, cb_off, cbits), cm(comp::CB, cr_off, cbits))
    } else {
        (cm(comp::CB, cb_off, cbits), cm(comp::CR, cr_off, cbits))
    };
    let p0 = plane(0, stride, h as u64, w, h, 1, 1, bytes * 8, &[ycomp]);
    let p1 = plane(coff, stride, ch as u64, cw, ch, 2, chroma_rows_div, bytes * 16, &[c0, c1]);
    let total = coff + stride * ch as u64;
    finish(fmt, fourcc, &[p0, p1], (stride / bytes as u64) as u32, total, siting::COSITED_HORIZONTAL)
}

fn finish(fmt: i32, fourcc: u32, planes: &[PlaneInfo], pixel_stride: u32, total: u64, chroma: i64) -> Result<Layout, LayoutError> {
    if total == 0 || total > MAX_PIXEL_BYTES {
        return Err(LayoutError::Unsupported);
    }
    let mut p = [PlaneInfo::default(); 4];
    p[..planes.len()].copy_from_slice(planes);
    Ok(Layout {
        format: fmt,
        fourcc,
        modifier: drm::MOD_LINEAR,
        nplanes: planes.len() as u8,
        planes: p,
        pixel_stride,
        data_len: total as u32,
        meta_offset: align_up(total, PAGE as u64) as u32,
        chroma_siting: chroma,
    })
}

/// Row alignment in bytes of packed formats (see the module doc).
pub const ROW_ALIGN: u64 = 256;

/// The layout of a buffer of a concrete format (resolve `IMPLEMENTATION_DEFINED` with [`resolve_format`] first).
pub fn compute_layout(w: u32, h: u32, fmt: i32) -> Result<Layout, LayoutError> {
    if let Some((bpp, fourcc, comps, ncomp)) = packed(fmt) {
        check_dims(w, h)?;
        let pixel_stride = align_up(w as u64, ROW_ALIGN / gcd(bpp, ROW_ALIGN as u32) as u64);
        let stride = pixel_stride * bpp as u64;
        let incr = bpp * 8;
        let p0 = plane(0, stride, h as u64, w, h, 1, 1, incr, &comps[..ncomp as usize]);
        return finish(fmt, fourcc, &[p0], pixel_stride as u32, stride * h as u64, siting::NONE);
    }
    match fmt {
        hal::BLOB => {
            if w == 0 || h != 1 {
                return Err(LayoutError::BadDescriptor);
            }
            let p0 = plane(0, w as u64, 1, w, 1, 1, 1, 8, &[cm(comp::RAW, 0, 8)]);
            finish(fmt, drm::INVALID, &[p0], w, w as u64, siting::NONE)
        }
        hal::RAW10 | hal::RAW12 => {
            check_dims(w, h)?;
            let bits = if fmt == hal::RAW10 { 10u64 } else { 12 };
            let stride = align_up((w as u64 * bits).div_ceil(8), 16);
            let p0 = plane(0, stride, h as u64, w, h, 1, 1, bits as u32, &[cm(comp::RAW, 0, bits as u32)]);
            finish(fmt, drm::INVALID, &[p0], (stride * 8 / bits) as u32, stride * h as u64, siting::NONE)
        }
        hal::YCBCR_420_888 => semi_planar(w, h, fmt, drm::NV12, false, 2, 1, false),
        hal::YCRCB_420_SP => semi_planar(w, h, fmt, drm::NV21, true, 2, 1, false),
        hal::YCBCR_422_SP => semi_planar(w, h, fmt, drm::NV16, false, 1, 1, false),
        hal::YCBCR_P010 => semi_planar(w, h, fmt, drm::P010, false, 2, 2, true),
        hal::YCBCR_P210 => semi_planar(w, h, fmt, drm::P210, false, 1, 2, true),
        hal::YV12 => {
            check_dims(w, h)?;
            let ys = align_up(w as u64, 16);
            let cs = align_up(ys / 2, 16);
            let cw = w.div_ceil(2);
            let ch = h.div_ceil(2);
            let ysize = ys * h as u64;
            let crsize = cs * ch as u64;
            let p0 = plane(0, ys, h as u64, w, h, 1, 1, 8, &[cm(comp::Y, 0, 8)]);
            let p1 = plane(ysize, cs, ch as u64, cw, ch, 2, 2, 8, &[cm(comp::CR, 0, 8)]);
            let p2 = plane(ysize + crsize, cs, ch as u64, cw, ch, 2, 2, 8, &[cm(comp::CB, 0, 8)]);
            finish(fmt, drm::YVU420, &[p0, p1, p2], ys as u32, ysize + 2 * crsize, siting::COSITED_HORIZONTAL)
        }
        _ => Err(LayoutError::Unsupported),
    }
}

/// Every format [`compute_layout`] accepts (for tests and `isSupported`).
pub const SUPPORTED_FORMATS: &[i32] = &[
    hal::RGBA_8888,
    hal::RGBX_8888,
    hal::RGB_888,
    hal::RGB_565,
    hal::BGRA_8888,
    hal::YCBCR_422_SP,
    hal::YCRCB_420_SP,
    hal::YCBCR_422_I,
    hal::RGBA_FP16,
    hal::RAW16,
    hal::BLOB,
    hal::YCBCR_420_888,
    hal::RAW10,
    hal::RAW12,
    hal::RGBA_1010102,
    hal::Y8,
    hal::Y16,
    hal::YV12,
    hal::DEPTH_16,
    hal::DEPTH_24_STENCIL_8,
    hal::DEPTH_32F,
    hal::DEPTH_32F_STENCIL_8,
    hal::STENCIL_8,
    hal::YCBCR_P010,
    hal::HSV_888,
    hal::R_8,
    hal::R_16_UINT,
    hal::RG_1616_UINT,
    hal::YCBCR_P210,
    hal::BGRA_1010102,
    hal::BGRX_1010102,
];

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    #[test]
    fn rgba8888_1080p_is_64_byte_aligned() {
        let l = compute_layout(1080, 1920, hal::RGBA_8888).unwrap();
        assert_eq!(l.nplanes, 1);
        assert_eq!(l.pixel_stride, 1088); // align_up(1080, 64): 256-byte rows
        assert_eq!(l.planes[0].stride, 1088 * 4);
        assert_eq!(l.planes[0].size, 1088 * 4 * 1920);
        assert_eq!(l.fourcc, u32::from_le_bytes(*b"AB24"));
        assert_eq!(l.meta_offset % PAGE, 0);
        assert!(l.meta_offset >= l.data_len && l.meta_offset - l.data_len < PAGE);
    }

    #[test]
    fn rgb888_stride_is_a_whole_number_of_pixels_and_256_aligned() {
        let l = compute_layout(100, 10, hal::RGB_888).unwrap();
        assert_eq!(l.pixel_stride, 256);
        assert_eq!(l.planes[0].stride, 768);
        assert_eq!(l.planes[0].stride % 256, 0);
        assert_eq!(l.fourcc, u32::from_le_bytes(*b"BG24"));
    }

    #[test]
    fn every_packed_format_has_exact_pixel_stride() {
        for &f in SUPPORTED_FORMATS {
            if f == hal::BLOB {
                continue;
            }
            for w in [1u32, 3, 17, 64, 100, 1080] {
                let l = compute_layout(w, 7, f).unwrap();
                assert_eq!(l.format, f);
                assert!(l.pixel_stride >= w || matches!(f, hal::YV12), "{f:#x} {w}");
                for p in l.planes() {
                    assert_eq!(p.offset % if f == hal::YV12 { 16 } else { 64 }, 0, "{f:#x} w={w}");
                    assert!(p.stride >= 1);
                    assert!(p.offset as u64 + p.size as u64 <= l.data_len as u64);
                }
                // planes do not overlap
                for i in 1..l.nplanes as usize {
                    let (a, b) = (l.planes[i - 1], l.planes[i]);
                    assert!(a.offset + a.size <= b.offset, "{f:#x} w={w}");
                }
            }
        }
    }

    #[test]
    fn nv12_layout() {
        let l = compute_layout(1280, 720, hal::YCBCR_420_888).unwrap();
        assert_eq!(l.fourcc, drm::NV12);
        assert_eq!(l.nplanes, 2);
        assert_eq!(l.planes[0].stride, 1280);
        assert_eq!(l.planes[0].size, 1280 * 720);
        assert_eq!(l.planes[1].offset, 1280 * 720);
        assert_eq!(l.planes[1].stride, 1280);
        assert_eq!(l.planes[1].size, 1280 * 360);
        assert_eq!((l.planes[1].w, l.planes[1].h), (640, 360));
        assert_eq!(l.planes[1].incr_bits, 16);
        assert_eq!(l.planes[1].components()[0].ty, comp::CB);
        assert_eq!(l.planes[1].components()[1].off_bits, 8);
        let nv21 = compute_layout(1280, 720, hal::YCRCB_420_SP).unwrap();
        assert_eq!(nv21.planes[1].components()[0].ty, comp::CR);
    }

    #[test]
    fn nv12_odd_size_rounds_chroma_up() {
        let l = compute_layout(5, 3, hal::YCBCR_420_888).unwrap();
        assert_eq!((l.planes[1].w, l.planes[1].h), (3, 2));
    }

    #[test]
    fn yv12_follows_the_android_rule() {
        let l = compute_layout(100, 50, hal::YV12).unwrap();
        assert_eq!(l.planes[0].stride, 112); // align(100,16)
        assert_eq!(l.planes[1].stride, 64); // align(112/2, 16)
        assert_eq!(l.planes[1].offset, 112 * 50);
        assert_eq!(l.planes[2].offset, 112 * 50 + 64 * 25);
        assert_eq!(l.planes[1].components()[0].ty, comp::CR);
        assert_eq!(l.planes[2].components()[0].ty, comp::CB);
        assert_eq!(l.fourcc, drm::YVU420);
        assert_eq!(l.data_len, 112 * 50 + 2 * 64 * 25);
    }

    #[test]
    fn blob_is_1d() {
        let l = compute_layout(12345, 1, hal::BLOB).unwrap();
        assert_eq!(l.planes[0].size, 12345);
        assert_eq!(l.pixel_stride, 12345);
        assert_eq!(compute_layout(12345, 2, hal::BLOB), Err(LayoutError::BadDescriptor));
        assert_eq!(compute_layout(0, 1, hal::BLOB), Err(LayoutError::BadDescriptor));
    }

    #[test]
    fn refusals() {
        assert_eq!(compute_layout(0, 10, hal::RGBA_8888), Err(LayoutError::BadDescriptor));
        assert_eq!(compute_layout(10, 0, hal::RGBA_8888), Err(LayoutError::BadDescriptor));
        assert_eq!(compute_layout(16385, 10, hal::RGBA_8888), Err(LayoutError::Unsupported));
        assert_eq!(compute_layout(16384, 16384, hal::RGBA_FP16), Err(LayoutError::Unsupported)); // 2 GiB
        assert_eq!(compute_layout(10, 10, hal::RAW_OPAQUE), Err(LayoutError::Unsupported));
        assert_eq!(compute_layout(10, 10, hal::IMPLEMENTATION_DEFINED), Err(LayoutError::Unsupported));
        assert_eq!(compute_layout(10, 10, 0x7777), Err(LayoutError::Unsupported));
        assert_eq!(compute_layout(1, 1, hal::UNSPECIFIED), Err(LayoutError::Unsupported));
    }

    #[test]
    fn implementation_defined_follows_usage() {
        assert_eq!(resolve_format(hal::RGBA_8888, 0), hal::RGBA_8888);
        assert_eq!(resolve_format(hal::IMPLEMENTATION_DEFINED, usage::GPU_TEXTURE), hal::RGBX_8888);
        assert_eq!(resolve_format(hal::IMPLEMENTATION_DEFINED, usage::VIDEO_ENCODER | usage::GPU_TEXTURE), hal::YCBCR_420_888);
        assert_eq!(resolve_format(hal::IMPLEMENTATION_DEFINED, usage::CAMERA_OUTPUT), hal::YCBCR_420_888);
        assert_eq!(resolve_format(hal::IMPLEMENTATION_DEFINED, usage::CAMERA_OUTPUT | usage::GPU_RENDER_TARGET), hal::RGBX_8888);
    }

    #[test]
    fn rgb565_components_are_the_little_endian_word() {
        let l = compute_layout(32, 2, hal::RGB_565).unwrap();
        let c = l.planes[0].components();
        assert_eq!((c[0].ty, c[0].off_bits, c[0].size_bits), (comp::R, 11, 5));
        assert_eq!((c[1].ty, c[1].off_bits, c[1].size_bits), (comp::G, 5, 6));
        assert_eq!((c[2].ty, c[2].off_bits, c[2].size_bits), (comp::B, 0, 5));
        assert_eq!(l.pixel_stride, 128);
    }

    #[test]
    fn usage_valid_bits() {
        assert_eq!(usage::VALID_BITS & usage::PROTECTED, usage::PROTECTED);
        assert_eq!(usage::VALID_BITS & (1 << 19), 0, "bit 19 is not an enumerator");
        assert_eq!(usage::VALID_BITS & (1 << 33), 0);
        assert_ne!(usage::VALID_BITS & (1 << 10), 0, "libui's removed bits stay accepted");
    }

    #[test]
    fn max_sizes_fit_the_handle_ints() {
        let l = compute_layout(16384, 16384, hal::RGBA_8888).unwrap(); // 1 GiB exactly
        assert!(l.data_len as u64 <= MAX_PIXEL_BYTES);
        assert_eq!(compute_layout(16384, 16384, hal::RGBA_8888).unwrap().meta_offset, 1 << 30);
    }
}
