//! Small helpers over [`rbbinder::Parcel`] for the C++ `android::Parcel` idioms libgui uses
//! (`libs/binder/Parcel.cpp`, `include/binder/Parcel.h`), plus the value types libgui puts
//! in parcels: `Rect`, `FloatRect`, `Region`.
//!
//! The conventions (all little endian, everything padded to 4 bytes):
//!
//! * `writeParcelable(p)`          = `int32 1` + `p.writeToParcel`  (`Parcel.cpp: writeParcelable`)
//! * `writeParcelableVector(v)`    = `int32 n` + n x (`int32 1` + element)  (`Parcel.h: writeData(vector<Parcelable>)`)
//! * an AIDL structured parcelable's own `writeToParcel` = `int32 total_size` + fields
//! * `writeVectorSize(v)`          = `int32 n` (the elements are written by the caller)
//! * `bool`, `int8`, enums         = one `int32`
//! * `LightFlattenable` fixed size (`Rect`, `StretchEffect`): the raw bytes, no length
//! * `LightFlattenable` variable (`Region`, `HdrMetadata`): `int32 byte_size` + raw bytes
//! * `Flattenable` (`GraphicBuffer`, `Fence`): `int32 byte_size`, `int32 fd_count`, the payload
//!   padded to 4, then `fd_count` flat binder objects (see `gbuf`)

use rbbinder::status::*;
use rbbinder::{PResult, Parcel};

/// Extra reads and writes missing from `rbbinder::Parcel`.
pub trait ParcelExt {
    /// Reads `n` bytes and skips the padding to a multiple of 4.
    fn read_raw(&mut self, n: usize) -> PResult<Vec<u8>>;
    /// An `int32` element count, checked to be non-negative and plausible for `min_elem` bytes
    /// per element still in the parcel (`SAFE_PARCEL_READ_SIZE`: ParcelUtils.h).
    fn read_count(&mut self, min_elem: usize) -> PResult<usize>;
    /// `writeParcelable`'s non-null marker: reads an int32 that must be 0 or 1.
    fn read_marker(&mut self) -> PResult<bool>;
    fn write_marker(&mut self, present: bool);
    fn read_f32x(&mut self, n: usize) -> PResult<Vec<f32>>;
    /// `Parcel::readByteVector`: `int32 n` + padded bytes (here also accepts -1 as empty).
    fn read_byte_vec(&mut self) -> PResult<Vec<u8>>;
    fn write_byte_vec(&mut self, v: &[u8]);
    /// An AIDL structured parcelable: `int32 size` + fields written by `f`. Returns nothing.
    fn write_structured(&mut self, f: impl FnOnce(&mut Parcel));
    /// Reads an AIDL structured parcelable body (the size word, then `f`), then skips to the end
    /// (so trailing fields of a newer writer are ignored, like generated code does).
    fn read_structured<T>(&mut self, f: impl FnOnce(&mut Parcel) -> PResult<T>) -> PResult<T>;
}

fn pad4(n: usize) -> usize {
    (n + 3) & !3
}

impl ParcelExt for Parcel {
    fn read_raw(&mut self, n: usize) -> PResult<Vec<u8>> {
        let pos = self.data_position();
        let padded = pad4(n);
        if padded > self.data_avail() {
            return Err(NOT_ENOUGH_DATA);
        }
        let v = self.data()[pos..pos + n].to_vec();
        self.set_data_position(pos + padded)?;
        Ok(v)
    }

    fn read_count(&mut self, min_elem: usize) -> PResult<usize> {
        let n = self.read_i32()?;
        if n < 0 {
            return Err(BAD_VALUE);
        }
        let n = n as usize;
        if n.checked_mul(min_elem.max(1)).ok_or(BAD_VALUE)? > self.data_avail() {
            return Err(BAD_VALUE);
        }
        Ok(n)
    }

    fn read_marker(&mut self) -> PResult<bool> {
        match self.read_i32()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(BAD_VALUE),
        }
    }

    fn write_marker(&mut self, present: bool) {
        self.write_i32(present as i32);
    }

    fn read_f32x(&mut self, n: usize) -> PResult<Vec<f32>> {
        (0..n).map(|_| self.read_f32()).collect()
    }

    fn read_byte_vec(&mut self) -> PResult<Vec<u8>> {
        let n = self.read_i32()?;
        if n <= 0 {
            return Ok(Vec::new());
        }
        self.read_raw(n as usize)
    }

    fn write_byte_vec(&mut self, v: &[u8]) {
        self.write_i32(v.len() as i32);
        self.write_bytes_padded(v);
    }

    fn write_structured(&mut self, f: impl FnOnce(&mut Parcel)) {
        let start = self.begin_parcelable();
        f(self);
        self.end_parcelable(start);
    }

    fn read_structured<T>(&mut self, f: impl FnOnce(&mut Parcel) -> PResult<T>) -> PResult<T> {
        let end = self.read_parcelable_end()?.ok_or(UNEXPECTED_NULL)?;
        let v = f(self)?;
        if self.data_position() > end {
            return Err(BAD_VALUE);
        }
        self.skip_to(end)?;
        Ok(v)
    }
}

// ---- Rect, FloatRect, Region -------------------------------------------------------

/// `android::Rect` (`libs/ui/include/ui/Rect.h`): `LightFlattenablePod`, 16 bytes on the wire,
/// order left, top, right, bottom (the `ARect` layout).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    /// `Rect::INVALID_RECT` (`Rect.cpp:23`).
    pub const INVALID: Rect = Rect { left: 0, top: 0, right: -1, bottom: -1 };
    /// `Rect::EMPTY_RECT` (`Rect.cpp:24`).
    pub const EMPTY: Rect = Rect { left: 0, top: 0, right: 0, bottom: 0 };

    pub fn new(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect { left, top, right, bottom }
    }
    pub fn from_size(w: i32, h: i32) -> Rect {
        Rect { left: 0, top: 0, right: w, bottom: h }
    }
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
    /// `Rect::isValid`: width and height not negative.
    pub fn is_valid(&self) -> bool {
        self.width() >= 0 && self.height() >= 0
    }
    pub fn is_empty(&self) -> bool {
        self.width() <= 0 || self.height() <= 0
    }
    pub fn write(&self, p: &mut Parcel) {
        p.write_i32(self.left);
        p.write_i32(self.top);
        p.write_i32(self.right);
        p.write_i32(self.bottom);
    }
    pub fn read(p: &mut Parcel) -> PResult<Rect> {
        Ok(Rect { left: p.read_i32()?, top: p.read_i32()?, right: p.read_i32()?, bottom: p.read_i32()? })
    }
}

/// `android::FloatRect`. The layer state writes it in the order top, left, bottom, right
/// (`LayerState.cpp: layer_state_t::write`, `crop.top, crop.left, crop.bottom, crop.right`).
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct FloatRect {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl FloatRect {
    /// `crop({0, 0, -1, -1})` in the `layer_state_t` constructor: "no crop".
    pub const INVALID: FloatRect = FloatRect { left: 0.0, top: 0.0, right: -1.0, bottom: -1.0 };
    pub fn is_valid(&self) -> bool {
        self.right >= self.left && self.bottom >= self.top
    }
    pub fn write_tlbr(&self, p: &mut Parcel) {
        p.write_f32(self.top);
        p.write_f32(self.left);
        p.write_f32(self.bottom);
        p.write_f32(self.right);
    }
    pub fn read_tlbr(p: &mut Parcel) -> PResult<FloatRect> {
        let top = p.read_f32()?;
        let left = p.read_f32()?;
        let bottom = p.read_f32()?;
        let right = p.read_f32()?;
        Ok(FloatRect { left, top, right, bottom })
    }
}

/// `android::Region`: a list of rects (`Region.cpp: flatten`: `uint32 n` + n rects) written as a
/// non-fixed-size `LightFlattenable`: an `int32` byte size in front.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Region {
    pub rects: Vec<Rect>,
}

impl Region {
    pub fn from_rects(rects: Vec<Rect>) -> Region {
        Region { rects }
    }
    pub fn write(&self, p: &mut Parcel) {
        p.write_i32(4 + 16 * self.rects.len() as i32);
        p.write_u32(self.rects.len() as u32);
        for r in &self.rects {
            r.write(p);
        }
    }
    pub fn read(p: &mut Parcel) -> PResult<Region> {
        let size = p.read_i32()?;
        if size < 4 || size as usize > p.data_avail() {
            return Err(BAD_VALUE);
        }
        let start = p.data_position();
        let n = p.read_u32()? as usize;
        if n.checked_mul(16).ok_or(BAD_VALUE)? + 4 > size as usize {
            return Err(NO_MEMORY);
        }
        let mut rects = Vec::with_capacity(n.min(4096));
        for _ in 0..n {
            rects.push(Rect::read(p)?);
        }
        p.set_data_position(start + pad4(size as usize))?;
        Ok(Region { rects })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_is_16_bytes_ltrb() {
        let mut p = Parcel::new();
        Rect::new(1, 2, 3, 4).write(&mut p);
        assert_eq!(p.data(), &[1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 4, 0, 0, 0]);
        p.rewind();
        assert_eq!(Rect::read(&mut p).unwrap(), Rect::new(1, 2, 3, 4));
    }

    #[test]
    fn float_rect_is_tlbr() {
        let mut p = Parcel::new();
        FloatRect { left: 1.0, top: 2.0, right: 3.0, bottom: 4.0 }.write_tlbr(&mut p);
        p.rewind();
        assert_eq!(p.read_f32().unwrap(), 2.0); // top first
        assert_eq!(p.read_f32().unwrap(), 1.0);
        assert_eq!(p.read_f32().unwrap(), 4.0);
        assert_eq!(p.read_f32().unwrap(), 3.0);
    }

    #[test]
    fn region_has_byte_size_prefix() {
        let mut p = Parcel::new();
        Region::from_rects(vec![Rect::new(0, 0, 10, 10)]).write(&mut p);
        // size = 4 + 16 = 20, count = 1, then the rect
        assert_eq!(&p.data()[..8], &[20, 0, 0, 0, 1, 0, 0, 0]);
        assert_eq!(p.data_size(), 4 + 20);
        p.rewind();
        assert_eq!(Region::read(&mut p).unwrap().rects, vec![Rect::new(0, 0, 10, 10)]);
        let mut p = Parcel::new();
        Region::default().write(&mut p);
        assert_eq!(p.data(), &[4, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn hostile_region_is_rejected() {
        let mut p = Parcel::from_bytes(vec![8, 0, 0, 0, 0xff, 0xff, 0xff, 0x7f]);
        assert!(Region::read(&mut p).is_err());
    }

    #[test]
    fn structured_roundtrip_and_skip_unknown_tail() {
        let mut p = Parcel::new();
        p.write_structured(|p| {
            p.write_i32(7);
            p.write_i32(99); // a newer field we do not know
        });
        p.write_i32(5);
        p.rewind();
        let v = p.read_structured(|p| p.read_i32()).unwrap();
        assert_eq!(v, 7);
        assert_eq!(p.read_i32().unwrap(), 5);
    }

    #[test]
    fn count_is_bounded() {
        let mut p = Parcel::from_bytes(vec![0xff, 0xff, 0xff, 0x7f]);
        assert!(p.read_count(4).is_err());
        let mut p = Parcel::from_bytes(vec![0xff, 0xff, 0xff, 0xff]);
        assert!(p.read_count(4).is_err());
    }

    #[test]
    fn byte_vec_pads() {
        let mut p = Parcel::new();
        p.write_byte_vec(&[1, 2, 3]);
        assert_eq!(p.data(), &[3, 0, 0, 0, 1, 2, 3, 0]);
        p.rewind();
        assert_eq!(p.read_byte_vec().unwrap(), vec![1, 2, 3]);
    }
}
