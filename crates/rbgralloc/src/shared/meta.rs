//! The standard buffer metadata (`StandardMetadataType`) encoded and decoded exactly like the stable-C support header
//! `android/hardware/graphics/mapper/utils/IMapperMetadataTypes.h` (`MetadataWriter` / `MetadataReader` and the
//! `MetadataValue` specialisations; port of the C++ with the same size-query semantics):
//!
//! * every value starts with the header `int64 len, name bytes ("android.hardware.graphics.common.StandardMetadataType",
//!   no NUL), int64 value`;
//! * integers and enums are raw little endian of their own width (`uint64_t` 8, `uint32_t` 4, `PixelFormat`/`Dataspace`/
//!   `BlendMode` int32 4, `BufferUsage` int64 8); strings and byte arrays are `int64 len` + bytes; an `ExtendableType` is
//!   a string + `int64 value`; `PLANE_LAYOUTS` / `CROP` / `SMPTE*` as in the header (the code, not the prose of the AIDL
//!   comment, is authoritative: `PlaneLayout` also writes `heightInSamples`);
//! * an unset `SMPTE2086` / `CTA861_3` / `SMPTE2094_*` encodes as **zero bytes**;
//! * the writer counts the size it *would* need and writes only the items that fit while space remains, so a caller can
//!   ask with a null buffer, or with a small one and retry (what `Gralloc5.cpp` does with its 128 byte `FatVector`).
//!
//! Pure `no_std`, no allocation: shared by the service (tests, dumps) and the bionic mapper.

use core::ptr;

use super::format::{Layout, PlaneInfo};
use super::page::{self, HDR_MAX, Mutable, Update};

pub const STD_TYPE_NAME: &[u8] = b"android.hardware.graphics.common.StandardMetadataType";
pub const NAME_PLANE_COMPONENT_TYPE: &[u8] = b"android.hardware.graphics.common.PlaneLayoutComponentType";
pub const NAME_COMPRESSION: &[u8] = b"android.hardware.graphics.common.Compression";
pub const NAME_INTERLACED: &[u8] = b"android.hardware.graphics.common.Interlaced";
pub const NAME_CHROMA_SITING: &[u8] = b"android.hardware.graphics.common.ChromaSiting";

/// `AIMapper_Error`
pub mod err {
    pub const NONE: i32 = 0;
    pub const BAD_DESCRIPTOR: i32 = 1;
    pub const BAD_BUFFER: i32 = 2;
    pub const BAD_VALUE: i32 = 3;
    pub const NO_RESOURCES: i32 = 5;
    pub const UNSUPPORTED: i32 = 7;
}

/// `StandardMetadataType` values.
pub mod ty {
    pub const INVALID: i64 = 0;
    pub const BUFFER_ID: i64 = 1;
    pub const NAME: i64 = 2;
    pub const WIDTH: i64 = 3;
    pub const HEIGHT: i64 = 4;
    pub const LAYER_COUNT: i64 = 5;
    pub const PIXEL_FORMAT_REQUESTED: i64 = 6;
    pub const PIXEL_FORMAT_FOURCC: i64 = 7;
    pub const PIXEL_FORMAT_MODIFIER: i64 = 8;
    pub const USAGE: i64 = 9;
    pub const ALLOCATION_SIZE: i64 = 10;
    pub const PROTECTED_CONTENT: i64 = 11;
    pub const COMPRESSION: i64 = 12;
    pub const INTERLACED: i64 = 13;
    pub const CHROMA_SITING: i64 = 14;
    pub const PLANE_LAYOUTS: i64 = 15;
    pub const CROP: i64 = 16;
    pub const DATASPACE: i64 = 17;
    pub const BLEND_MODE: i64 = 18;
    pub const SMPTE2086: i64 = 19;
    pub const CTA861_3: i64 = 20;
    pub const SMPTE2094_40: i64 = 21;
    pub const SMPTE2094_10: i64 = 22;
    pub const STRIDE: i64 = 23;
    pub const LAST: i64 = 23;
}

/// Types a client may set (`DATASPACE`, `SMPTE2086`, `CTA861_3`, `BLEND_MODE` are required by the framework; the rest is
/// what Gralloc4 allows).
pub const fn is_settable(t: i64) -> bool {
    matches!(t, ty::CROP | ty::DATASPACE | ty::BLEND_MODE | ty::SMPTE2086 | ty::CTA861_3 | ty::SMPTE2094_40 | ty::SMPTE2094_10)
}

/// Types that are constant for the life of the buffer (`setMetadata` answers `BAD_VALUE`).
pub const fn is_constant(t: i64) -> bool {
    matches!(t, ty::BUFFER_ID | ty::NAME | ty::WIDTH | ty::HEIGHT | ty::LAYER_COUNT | ty::PIXEL_FORMAT_REQUESTED | ty::USAGE)
}

/// Everything the encoders need to know about one buffer.
pub struct Info<'a> {
    pub id: u64,
    pub name: &'a [u8],
    pub width: u64,
    pub height: u64,
    pub layers: u64,
    pub format_requested: i32,
    pub usage: u64,
    pub alloc_size: u64,
    pub protected: u64,
    pub layout: &'a Layout,
    pub mutable: &'a Mutable,
}

// ---- writer ---------------------------------------------------------------------------------------------------------

/// `MetadataWriter`
pub struct Writer {
    dest: *mut u8,
    remaining: usize,
    desired: i32,
}

impl Writer {
    /// # Safety
    /// `dest` must be valid for writes of `cap` bytes (it may be null with `cap == 0`).
    pub unsafe fn new(dest: *mut u8, cap: usize) -> Writer {
        Writer { dest, remaining: cap, desired: 0 }
    }

    /// The size needed so far, or `-AIMAPPER_ERROR_BAD_VALUE` after an overflow.
    pub fn desired_size(&self) -> i32 {
        self.desired
    }

    fn reserve(&mut self, n: usize) -> Option<*mut u8> {
        if self.desired < 0 {
            return None;
        }
        let sum = self.desired as i64 + n as i64;
        if sum > i32::MAX as i64 {
            self.desired = -err::BAD_VALUE;
            self.remaining = 0;
            return None;
        }
        self.desired = sum as i32;
        if n > self.remaining {
            self.remaining = 0;
            None
        } else {
            self.remaining -= n;
            let p = self.dest;
            // SAFETY: `n <= remaining` bytes are left in the destination the constructor vouched for.
            self.dest = unsafe { self.dest.add(n) };
            Some(p)
        }
    }

    fn raw(&mut self, b: &[u8]) -> &mut Self {
        if let Some(p) = self.reserve(b.len()) {
            if !b.is_empty() {
                // SAFETY: `reserve` handed out `b.len()` writable bytes.
                unsafe { ptr::copy_nonoverlapping(b.as_ptr(), p, b.len()) };
            }
        }
        self
    }

    pub fn i64(&mut self, v: i64) -> &mut Self {
        self.raw(&v.to_le_bytes())
    }
    pub fn u64(&mut self, v: u64) -> &mut Self {
        self.raw(&v.to_le_bytes())
    }
    pub fn i32(&mut self, v: i32) -> &mut Self {
        self.raw(&v.to_le_bytes())
    }
    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.raw(&v.to_le_bytes())
    }
    pub fn f32(&mut self, v: f32) -> &mut Self {
        self.raw(&v.to_le_bytes())
    }
    /// `write(std::string_view)` / `write(std::vector<uint8_t>)`: `int64 len` + bytes.
    pub fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.i64(b.len() as i64);
        self.raw(b)
    }
    /// `write(ExtendableType)`
    pub fn extendable(&mut self, name: &[u8], value: i64) -> &mut Self {
        self.bytes(name);
        self.i64(value)
    }
    /// `writeHeader<HEADER>()`
    pub fn header(&mut self, t: i64) -> &mut Self {
        self.bytes(STD_TYPE_NAME);
        self.i64(t)
    }
}

// ---- reader ---------------------------------------------------------------------------------------------------------

/// `MetadataReader`
pub struct Reader<'a> {
    src: &'a [u8],
    ok: bool,
}

impl<'a> Reader<'a> {
    pub fn new(src: &'a [u8]) -> Self {
        Reader { src, ok: true }
    }
    pub fn ok(&self) -> bool {
        self.ok
    }
    pub fn remaining(&self) -> usize {
        self.src.len()
    }
    fn advance(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.ok && self.src.len() >= n {
            let (a, b) = self.src.split_at(n);
            self.src = b;
            Some(a)
        } else {
            self.ok = false;
            None
        }
    }
    pub fn i64(&mut self) -> Option<i64> {
        self.advance(8).map(|b| i64::from_le_bytes(b.try_into().unwrap()))
    }
    pub fn i32(&mut self) -> Option<i32> {
        self.advance(4).map(|b| i32::from_le_bytes(b.try_into().unwrap()))
    }
    pub fn f32(&mut self) -> Option<f32> {
        self.advance(4).map(|b| f32::from_le_bytes(b.try_into().unwrap()))
    }
    pub fn bytes(&mut self) -> &'a [u8] {
        let len = self.i64().unwrap_or(0);
        if len < 0 {
            self.ok = false;
            return &[];
        }
        self.advance(len as usize).unwrap_or(&[])
    }
    /// `checkHeader<HEADER>()`
    pub fn check_header(&mut self, t: i64) -> &mut Self {
        if self.bytes() != STD_TYPE_NAME {
            self.ok = false;
        }
        if self.i64() != Some(t) {
            self.ok = false;
        }
        self
    }
}

// ---- encode ---------------------------------------------------------------------------------------------------------

fn plane_layouts(w: &mut Writer, planes: &[PlaneInfo]) {
    w.i64(planes.len() as i64);
    for p in planes {
        w.i64(p.components().len() as i64);
        for c in p.components() {
            w.extendable(NAME_PLANE_COMPONENT_TYPE, c.ty as i64).i64(c.off_bits as i64).i64(c.size_bits as i64);
        }
        w.i64(p.offset as i64)
            .i64(p.incr_bits as i64)
            .i64(p.stride as i64)
            .i64(p.w as i64)
            .i64(p.h as i64)
            .i64(p.size as i64)
            .i64(p.hsub as i64)
            .i64(p.vsub as i64);
    }
}

/// Encodes standard metadata `t` of `info` into `dest[..cap]` and returns the size needed (`MetadataValue::encode`), or
/// `-UNSUPPORTED` for a type this mapper does not know. An unset optional value returns 0.
///
/// # Safety
/// `dest` must be valid for writes of `cap` bytes (null with `cap == 0` is fine).
pub unsafe fn encode_standard(t: i64, info: &Info<'_>, dest: *mut u8, cap: usize) -> i32 {
    // SAFETY: forwarded contract.
    let mut w = unsafe { Writer::new(dest, cap) };
    let l = info.layout;
    match t {
        ty::BUFFER_ID => w.header(t).u64(info.id),
        ty::NAME => w.header(t).bytes(info.name),
        ty::WIDTH => w.header(t).u64(info.width),
        ty::HEIGHT => w.header(t).u64(info.height),
        ty::LAYER_COUNT => w.header(t).u64(info.layers),
        ty::PIXEL_FORMAT_REQUESTED => w.header(t).i32(info.format_requested),
        ty::PIXEL_FORMAT_FOURCC => w.header(t).u32(l.fourcc),
        ty::PIXEL_FORMAT_MODIFIER => w.header(t).u64(l.modifier),
        ty::USAGE => w.header(t).u64(info.usage),
        ty::ALLOCATION_SIZE => w.header(t).u64(info.alloc_size),
        ty::PROTECTED_CONTENT => w.header(t).u64(info.protected),
        ty::COMPRESSION => w.header(t).extendable(NAME_COMPRESSION, 0),
        ty::INTERLACED => w.header(t).extendable(NAME_INTERLACED, 0),
        ty::CHROMA_SITING => w.header(t).extendable(NAME_CHROMA_SITING, l.chroma_siting),
        ty::PLANE_LAYOUTS => {
            w.header(t);
            plane_layouts(&mut w, l.planes());
            &mut w
        }
        ty::CROP => {
            // one Rect per plane layout, measured in samples of that plane; the default is the whole plane
            w.header(t).i64(l.nplanes as i64);
            for (i, p) in l.planes().iter().enumerate() {
                let r = if (i as u32) < info.mutable.crop_count { info.mutable.crop[i] } else { [0, 0, p.w as i32, p.h as i32] };
                w.i32(r[0]).i32(r[1]).i32(r[2]).i32(r[3]);
            }
            &mut w
        }
        ty::DATASPACE => w.header(t).i32(info.mutable.dataspace),
        ty::BLEND_MODE => w.header(t).i32(info.mutable.blend_mode),
        ty::SMPTE2086 => {
            if let Some(f) = info.mutable.smpte2086 {
                w.header(t);
                for x in f {
                    w.f32(x);
                }
            }
            &mut w
        }
        ty::CTA861_3 => {
            if let Some(f) = info.mutable.cta861_3 {
                w.header(t).f32(f[0]).f32(f[1]);
            }
            &mut w
        }
        ty::SMPTE2094_40 => {
            if info.mutable.smpte2094_40_len > 0 {
                w.header(t).bytes(&info.mutable.smpte2094_40[..info.mutable.smpte2094_40_len as usize]);
            }
            &mut w
        }
        ty::SMPTE2094_10 => {
            if info.mutable.smpte2094_10_len > 0 {
                w.header(t).bytes(&info.mutable.smpte2094_10[..info.mutable.smpte2094_10_len as usize]);
            }
            &mut w
        }
        ty::STRIDE => w.header(t).u32(l.pixel_stride),
        _ => return -err::UNSUPPORTED,
    };
    w.desired_size()
}

// ---- decode (setMetadata) ---------------------------------------------------------------------------------------------

/// Decodes `bytes` as standard metadata `t` and applies it to the page at `base`. Returns an `AIMapper_Error`:
/// `NONE`, `BAD_VALUE` (constant field, or malformed value), `UNSUPPORTED` (read-only or unknown type).
///
/// # Safety
/// `base` must point at the mapped metadata page (>= 4096 writable bytes, 8 aligned). `nplanes` is the buffer's plane count.
pub unsafe fn apply_set(base: *mut u8, nplanes: usize, t: i64, bytes: &[u8]) -> i32 {
    if is_constant(t) {
        return err::BAD_VALUE;
    }
    if !is_settable(t) {
        return err::UNSUPPORTED;
    }
    let mut r = Reader::new(bytes);
    // the optional ones: an empty byte stream means "unset"
    let unset_ok = matches!(t, ty::SMPTE2086 | ty::CTA861_3 | ty::SMPTE2094_40 | ty::SMPTE2094_10) && bytes.is_empty();
    let update = if unset_ok {
        match t {
            ty::SMPTE2086 => Update::Smpte2086(None),
            ty::CTA861_3 => Update::Cta861_3(None),
            ty::SMPTE2094_40 => Update::Smpte2094_40(None),
            _ => Update::Smpte2094_10(None),
        }
    } else {
        r.check_header(t);
        match t {
            ty::DATASPACE => match r.i32() {
                Some(v) if r.ok() => Update::Dataspace(v),
                _ => return err::BAD_VALUE,
            },
            ty::BLEND_MODE => match r.i32() {
                Some(v) if r.ok() => Update::BlendMode(v),
                _ => return err::BAD_VALUE,
            },
            ty::SMPTE2086 => {
                let mut f = [0f32; 10];
                for x in f.iter_mut() {
                    *x = r.f32().unwrap_or(0.0);
                }
                if !r.ok() {
                    return err::BAD_VALUE;
                }
                Update::Smpte2086(Some(f))
            }
            ty::CTA861_3 => {
                let a = r.f32().unwrap_or(0.0);
                let b = r.f32().unwrap_or(0.0);
                if !r.ok() {
                    return err::BAD_VALUE;
                }
                Update::Cta861_3(Some([a, b]))
            }
            ty::SMPTE2094_40 | ty::SMPTE2094_10 => {
                let b = r.bytes();
                if !r.ok() || b.len() > HDR_MAX {
                    return err::BAD_VALUE;
                }
                if t == ty::SMPTE2094_40 { Update::Smpte2094_40(Some(b)) } else { Update::Smpte2094_10(Some(b)) }
            }
            ty::CROP => {
                let n = r.i64().unwrap_or(-1);
                if !r.ok() || n < 0 || n as usize > nplanes || n > 4 {
                    return err::BAD_VALUE;
                }
                let mut rects = [[0i32; 4]; 4];
                for rect in rects.iter_mut().take(n as usize) {
                    for v in rect.iter_mut() {
                        *v = r.i32().unwrap_or(0);
                    }
                    if rect[0] < 0 || rect[1] < 0 || rect[2] < rect[0] || rect[3] < rect[1] {
                        return err::BAD_VALUE;
                    }
                }
                if !r.ok() || r.remaining() != 0 {
                    return err::BAD_VALUE;
                }
                // SAFETY: the page contract of this function.
                return if unsafe { page::write_mutable(base, Update::Crop(&rects[..n as usize])) } { err::NONE } else { err::BAD_VALUE };
            }
            _ => return err::UNSUPPORTED,
        }
    };
    if !r.ok() {
        return err::BAD_VALUE;
    }
    // SAFETY: the page contract of this function.
    if unsafe { page::write_mutable(base, update) } { err::NONE } else { err::BAD_VALUE }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::shared::format::{self, hal};
    use crate::golden;
    use std::vec;
    use std::vec::Vec;

    fn enc(t: i64, info: &Info<'_>) -> Vec<u8> {
        // SAFETY: null/0 is allowed.
        let need = unsafe { encode_standard(t, info, core::ptr::null_mut(), 0) };
        assert!(need >= 0, "type {t}: {need}");
        let mut v = vec![0u8; need as usize];
        // SAFETY: `v` is `need` bytes.
        let got = unsafe { encode_standard(t, info, v.as_mut_ptr(), v.len()) };
        assert_eq!(got, need);
        v
    }

    fn rgba() -> (Layout, Mutable) {
        (format::compute_layout(100, 10, hal::RGBA_8888).unwrap(), Mutable::default())
    }
    fn info<'a>(l: &'a Layout, m: &'a Mutable) -> Info<'a> {
        Info {
            id: 0x1122_3344_5566_7788,
            name: b"foo",
            width: 1920,
            height: 10,
            layers: 1,
            format_requested: hal::RGBA_8888,
            usage: 0x933 | (1 << 32),
            alloc_size: 4096 * 3,
            protected: 0,
            layout: l,
            mutable: m,
        }
    }

    #[test]
    fn golden_scalars_and_strings() {
        let (l, m) = rgba();
        let i = info(&l, &m);
        assert_eq!(enc(ty::WIDTH, &i), golden::get("WIDTH_1920"));
        assert_eq!(enc(ty::NAME, &i), golden::get("NAME_foo"));
        assert_eq!(enc(ty::PIXEL_FORMAT_REQUESTED, &i), golden::get("FMT_RGBA"));
        assert_eq!(enc(ty::PIXEL_FORMAT_FOURCC, &i), golden::get("FOURCC_AB24"));
        assert_eq!(enc(ty::USAGE, &i), golden::get("USAGE"));
        assert_eq!(enc(ty::PROTECTED_CONTENT, &i), golden::get("PROTECTED_0"));
        assert_eq!(enc(ty::STRIDE, &i), golden::get("STRIDE_128"));
        assert_eq!(enc(ty::COMPRESSION, &i), golden::get("COMPRESSION_NONE"));
        assert_eq!(enc(ty::INTERLACED, &i), golden::get("INTERLACED_NONE"));
        assert_eq!(enc(ty::CHROMA_SITING, &i), golden::get("CHROMA_NONE"));
        assert_eq!(enc(ty::HEIGHT, &i).len(), 53 + 8 + 8 + 8);
        assert_eq!(STD_TYPE_NAME.len(), 53);
    }

    #[test]
    fn golden_plane_layouts_rgba_and_nv12() {
        let (l, m) = rgba();
        assert_eq!(enc(ty::PLANE_LAYOUTS, &info(&l, &m)), golden::get("PLANES_RGBA_100x10"));
        let nv = format::compute_layout(100, 10, hal::YCBCR_420_888).unwrap();
        assert_eq!(enc(ty::PLANE_LAYOUTS, &info(&nv, &m)), golden::get("PLANES_NV12_100x10"));
    }

    #[test]
    fn golden_crop_default_and_set() {
        let (l, m) = rgba();
        assert_eq!(enc(ty::CROP, &info(&l, &m)), golden::get("CROP_default_rgba"));
        let mut m2 = Mutable::default();
        m2.crop_count = 1;
        m2.crop[0] = [3, 4, 50, 8];
        let b = enc(ty::CROP, &info(&l, &m2));
        assert_eq!(&b[b.len() - 16..], &[3, 0, 0, 0, 4, 0, 0, 0, 50, 0, 0, 0, 8, 0, 0, 0]);
    }

    #[test]
    fn golden_mutable_values() {
        let (l, _) = rgba();
        let mut m = Mutable::default();
        m.dataspace = 10 << 16 | 2 << 22 | 1 << 27; // DISPLAY_P3
        m.blend_mode = 2;
        m.smpte2086 = Some([0.68, 0.32, 0.265, 0.69, 0.15, 0.06, 0.3127, 0.329, 1000.0, 0.005]);
        m.cta861_3 = Some([1000.0, 400.0]);
        m.smpte2094_40_len = 3;
        m.smpte2094_40[..3].copy_from_slice(&[1, 2, 3]);
        let i = info(&l, &m);
        assert_eq!(enc(ty::DATASPACE, &i), golden::get("DATASPACE_DISPLAY_P3"));
        assert_eq!(enc(ty::BLEND_MODE, &i), golden::get("BLEND_PREMULT"));
        assert_eq!(enc(ty::SMPTE2086, &i), golden::get("SMPTE2086"));
        assert_eq!(enc(ty::CTA861_3, &i), golden::get("CTA"));
        assert_eq!(enc(ty::SMPTE2094_40, &i), golden::get("S2094_40"));
        // unset optionals are empty byte streams
        let u = Mutable::default();
        let i = info(&l, &u);
        assert!(enc(ty::SMPTE2086, &i).is_empty());
        assert!(enc(ty::CTA861_3, &i).is_empty());
        assert!(enc(ty::SMPTE2094_40, &i).is_empty());
        assert!(enc(ty::SMPTE2094_10, &i).is_empty());
    }

    #[test]
    fn size_query_semantics_match_the_cpp_writer() {
        let (l, m) = rgba();
        let i = info(&l, &m);
        let full = enc(ty::WIDTH, &i);
        // 128 byte buffer, as libui's FatVector: fits
        let mut small = [0u8; 128];
        // SAFETY: valid buffers.
        unsafe {
            assert_eq!(encode_standard(ty::WIDTH, &i, small.as_mut_ptr(), 128), full.len() as i32);
            assert_eq!(&small[..full.len()], &full[..]);
        }
    }

    #[test]
    fn the_cpp_writer_does_not_write_an_item_that_does_not_fit() {
        let (l, m) = rgba();
        let i = info(&l, &m);
        let mut buf = [0xAAu8; 60];
        // SAFETY: valid buffer.
        let n = unsafe { encode_standard(ty::WIDTH, &i, buf.as_mut_ptr(), 60) };
        assert_eq!(n, 77);
        // 8 bytes of name length written; the 53 name bytes need 61 > 52 remaining: skipped, and so is everything after
        assert_eq!(&buf[..8], &53i64.to_le_bytes());
        assert!(buf[8..].iter().all(|&b| b == 0xAA));
    }

    #[test]
    fn unknown_types_are_unsupported() {
        let (l, m) = rgba();
        let i = info(&l, &m);
        for t in [ty::INVALID, 24, 99, -1, i64::MAX] {
            // SAFETY: null/0.
            assert_eq!(unsafe { encode_standard(t, &i, core::ptr::null_mut(), 0) }, -err::UNSUPPORTED, "{t}");
        }
    }

    #[test]
    fn every_standard_type_encodes_for_every_format() {
        for &f in format::SUPPORTED_FORMATS {
            let (w, h) = if f == hal::BLOB { (4096, 1) } else { (33, 17) };
            let l = format::compute_layout(w, h, f).unwrap();
            let m = Mutable::default();
            let i = info(&l, &m);
            for t in 1..=ty::LAST {
                // SAFETY: null/0.
                let n = unsafe { encode_standard(t, &i, core::ptr::null_mut(), 0) };
                assert!(n >= 0, "format {f:#x} type {t}");
            }
        }
    }

    fn page_buf() -> Vec<u64> {
        let mut p = vec![0u64; 512];
        let h = page::Header { page_len: 4096, usage: 1, width: 10, height: 10, layers: 1, format_requested: 1, format_resolved: 1, pixel_stride: 16, ..Default::default() };
        // SAFETY: 4096 aligned bytes.
        unsafe { page::init(p.as_mut_ptr() as *mut u8, &h, b"t") };
        p
    }

    #[test]
    fn set_then_get_round_trip_for_every_settable_type() {
        let mut p = page_buf();
        let base = p.as_mut_ptr() as *mut u8;
        let (l, _) = rgba();
        let m0 = Mutable::default();
        let i0 = info(&l, &m0);
        // SAFETY: the page buffer is 4096 bytes.
        unsafe {
            for (t, name) in [
                (ty::DATASPACE, "DATASPACE_DISPLAY_P3"),
                (ty::BLEND_MODE, "BLEND_PREMULT"),
                (ty::SMPTE2086, "SMPTE2086"),
                (ty::CTA861_3, "CTA"),
                (ty::SMPTE2094_40, "S2094_40"),
            ] {
                assert_eq!(apply_set(base, 1, t, &golden::get(name)), err::NONE, "set {name}");
            }
            let m = page::read_mutable(base);
            let i = info(&l, &m);
            assert_eq!(enc(ty::DATASPACE, &i), golden::get("DATASPACE_DISPLAY_P3"));
            assert_eq!(enc(ty::BLEND_MODE, &i), golden::get("BLEND_PREMULT"));
            assert_eq!(enc(ty::SMPTE2086, &i), golden::get("SMPTE2086"));
            assert_eq!(enc(ty::CTA861_3, &i), golden::get("CTA"));
            assert_eq!(enc(ty::SMPTE2094_40, &i), golden::get("S2094_40"));
            // empty stream = unset
            assert_eq!(apply_set(base, 1, ty::SMPTE2086, &[]), err::NONE);
            assert_eq!(apply_set(base, 1, ty::SMPTE2094_40, &[]), err::NONE);
            let m = page::read_mutable(base);
            assert!(enc(ty::SMPTE2086, &info(&l, &m)).is_empty());
            // crop (what the golden for the default crop encodes, as a set)
            assert_eq!(apply_set(base, 1, ty::CROP, &golden::get("CROP_default_rgba")), err::NONE);
            let m = page::read_mutable(base);
            assert_eq!((m.crop_count, m.crop[0]), (1, [0, 0, 100, 10]));
            let _ = i0;
        }
    }

    #[test]
    fn set_refusals() {
        let mut p = page_buf();
        let base = p.as_mut_ptr() as *mut u8;
        // SAFETY: the page buffer is 4096 bytes.
        unsafe {
            let w = golden::get("WIDTH_1920");
            for t in [ty::BUFFER_ID, ty::NAME, ty::WIDTH, ty::HEIGHT, ty::LAYER_COUNT, ty::PIXEL_FORMAT_REQUESTED, ty::USAGE] {
                assert_eq!(apply_set(base, 1, t, &w), err::BAD_VALUE, "constant {t}");
            }
            for t in [ty::PIXEL_FORMAT_FOURCC, ty::PIXEL_FORMAT_MODIFIER, ty::ALLOCATION_SIZE, ty::PROTECTED_CONTENT, ty::COMPRESSION, ty::INTERLACED, ty::CHROMA_SITING, ty::PLANE_LAYOUTS, ty::STRIDE, 0, 24, 77] {
                assert_eq!(apply_set(base, 1, t, &w), err::UNSUPPORTED, "read-only {t}");
            }
            // wrong header type, truncated, trailing garbage-free but short, empty for a required one
            assert_eq!(apply_set(base, 1, ty::DATASPACE, &golden::get("BLEND_PREMULT")), err::BAD_VALUE);
            let d = golden::get("DATASPACE_DISPLAY_P3");
            assert_eq!(apply_set(base, 1, ty::DATASPACE, &d[..d.len() - 1]), err::BAD_VALUE);
            assert_eq!(apply_set(base, 1, ty::DATASPACE, &[]), err::BAD_VALUE);
            assert_eq!(apply_set(base, 1, ty::BLEND_MODE, &[]), err::BAD_VALUE);
            let s = golden::get("SMPTE2086");
            assert_eq!(apply_set(base, 1, ty::SMPTE2086, &s[..s.len() - 4]), err::BAD_VALUE);
            // a crop with more rects than planes
            let c = golden::get("CROP_default_rgba");
            assert_eq!(apply_set(base, 0, ty::CROP, &c), err::BAD_VALUE);
            // an HDR payload that is too large
            let mut big = golden::get("S2094_40");
            let n = 2000i64;
            big.truncate(69);
            big.extend(n.to_le_bytes());
            big.extend(vec![7u8; 2000]);
            assert_eq!(apply_set(base, 1, ty::SMPTE2094_40, &big), err::BAD_VALUE);
            // hostile lengths never panic
            let mut evil = golden::get("S2094_40");
            evil[69..77].copy_from_slice(&i64::MAX.to_le_bytes());
            assert_eq!(apply_set(base, 1, ty::SMPTE2094_40, &evil), err::BAD_VALUE);
            evil[69..77].copy_from_slice(&(-5i64).to_le_bytes());
            assert_eq!(apply_set(base, 1, ty::SMPTE2094_40, &evil), err::BAD_VALUE);
            // nothing above changed the page
            assert_eq!(page::read_mutable(base), Mutable::default());
        }
    }

    #[test]
    fn writer_overflow_is_reported_as_bad_value() {
        // SAFETY: null/0
        let mut w = unsafe { Writer::new(core::ptr::null_mut(), 0) };
        w.i64(0);
        w.desired = i32::MAX - 3;
        w.i64(1);
        assert_eq!(w.desired_size(), -err::BAD_VALUE);
        w.i64(1);
        assert_eq!(w.desired_size(), -err::BAD_VALUE, "stays in the error state");
    }
}
