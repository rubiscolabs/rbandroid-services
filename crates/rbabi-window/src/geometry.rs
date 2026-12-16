//! `android.graphics.Insets` and `android.graphics.Region` as they sit in a Parcel.
//!
//! * Insets: frameworks/base/graphics/java/android/graphics/Insets.java `writeToParcel`:
//!   `left, top, right, bottom` as four ints (not in the local checkout: fetched from
//!   android16-qpr2-release, `Insets.java:182`).
//! * Region: frameworks/base/graphics/java/android/graphics/Region.java:382 calls
//!   `nativeWriteToParcel`, which is libs/hwui/jni/Region.cpp:231 `Region_writeToParcel`: an
//!   NDK `AParcel_writeVector<int32_t>` of `left, top, right, bottom` for every rectangle the
//!   region iterates, i.e. an int32 element count (4 per rectangle) and the ints. NOT the
//!   libui `Region::flatten` format (see `sf::region` for that one).

use rbbinder::status::BAD_VALUE;
use rbbinder::{PResult, Parcel, Parcelable};

pub use rbabi_base::{Point, Rect, Size};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Insets {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Insets {
    pub const NONE: Insets = Insets { left: 0, top: 0, right: 0, bottom: 0 };
    pub fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Insets { left, top, right, bottom }
    }
}

impl Parcelable for Insets {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.left);
        p.write_i32(self.top);
        p.write_i32(self.right);
        p.write_i32(self.bottom);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(Insets { left: p.read_i32()?, top: p.read_i32()?, right: p.read_i32()?, bottom: p.read_i32()? })
    }
}

/// `android.graphics.Region` (a list of rectangles; the union is what matters). Java's
/// `Region.writeToParcel` emits the rectangles `SkRegion::Iterator` yields, which is the
/// minimal band decomposition; a Rust sender may send any rectangle list since the reader
/// (`Region_createFromParcel`) unions them.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Region {
    pub rects: Vec<Rect>,
}

impl Region {
    pub fn empty() -> Self {
        Region { rects: Vec::new() }
    }
    pub fn from_rect(r: Rect) -> Self {
        Region { rects: if r.is_empty() { vec![] } else { vec![r] } }
    }
}

impl Parcelable for Region {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32((self.rects.len() * 4) as i32);
        for r in &self.rects {
            p.write_i32(r.left);
            p.write_i32(r.top);
            p.write_i32(r.right);
            p.write_i32(r.bottom);
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        // AParcel_readVector<int32_t> of a null vector (-1) leaves it empty; the JNI then
        // checks `size % 4 == 0`.
        let v = p.read_i32_array()?.unwrap_or_default();
        if v.len() % 4 != 0 {
            return Err(BAD_VALUE);
        }
        Ok(Region { rects: v.chunks(4).map(|c| Rect::new(c[0], c[1], c[2], c[3])).collect() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::words;

    #[test]
    fn insets_four_ints() {
        let mut p = Parcel::new();
        Insets::new(1, 2, 3, 4).write_to_parcel(&mut p);
        assert_eq!(words(&p), vec![1, 2, 3, 4]); // Insets.java:182
        p.rewind();
        assert_eq!(Insets::read_from_parcel(&mut p).unwrap(), Insets::new(1, 2, 3, 4));
    }

    #[test]
    fn region_is_int_vector_of_rects() {
        let r = Region { rects: vec![Rect::new(0, 0, 10, 5), Rect::new(0, 5, 4, 9)] };
        let mut p = Parcel::new();
        r.write_to_parcel(&mut p);
        // Region.cpp:250 AParcel_writeVector(rects): count (8 ints), then the ints.
        assert_eq!(words(&p), vec![8, 0, 0, 10, 5, 0, 5, 4, 9]);
        p.rewind();
        assert_eq!(Region::read_from_parcel(&mut p).unwrap(), r);
        // empty region: a zero-length vector
        let mut p = Parcel::new();
        Region::empty().write_to_parcel(&mut p);
        assert_eq!(words(&p), vec![0]);
    }

    #[test]
    fn region_rejects_partial_rect() {
        let mut p = Parcel::new();
        p.write_i32_array(Some(&[1, 2, 3]));
        p.rewind();
        assert!(Region::read_from_parcel(&mut p).is_err());
    }
}
