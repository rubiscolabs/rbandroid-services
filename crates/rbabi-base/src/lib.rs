//! `android.graphics.Rect`, `Point`, ... as they sit in a Parcel.
//! Layouts: frameworks/base/graphics/java/android/graphics/{Rect,RectF,Point,PointF}.java
//! (`writeToParcel` writes the fields in order, no marker) and
//! frameworks/base/core/java/android/util/{Size,SizeF}.java.

use rbbinder::{PResult, Parcel, Parcelable};

macro_rules! ints {
    ($name:ident { $($f:ident),+ } $t:ty, $w:ident, $r:ident) => {
        #[derive(Debug, Clone, Copy, PartialEq, Default)]
        pub struct $name { $(pub $f: $t),+ }
        impl Parcelable for $name {
            fn write_to_parcel(&self, p: &mut Parcel) { $(p.$w(self.$f);)+ }
            fn read_from_parcel(p: &mut Parcel) -> PResult<Self> { Ok($name { $($f: p.$r()?),+ }) }
        }
    };
}
ints!(Rect { left, top, right, bottom } i32, write_i32, read_i32);
ints!(RectF { left, top, right, bottom } f32, write_f32, read_f32);
ints!(Point { x, y } i32, write_i32, read_i32);
impl Eq for Rect {}
impl Eq for Point {}
impl Eq for Size {}
ints!(PointF { x, y } f32, write_f32, read_f32);
ints!(Size { width, height } i32, write_i32, read_i32);
ints!(SizeF { width, height } f32, write_f32, read_f32);

impl Rect {
    pub fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Rect { left, top, right, bottom }
    }
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
    pub fn is_empty(&self) -> bool {
        self.left >= self.right || self.top >= self.bottom
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rect_layout_is_four_ints_in_order() {
        let mut p = Parcel::new();
        Rect::new(1, 2, 3, 4).write_to_parcel(&mut p);
        assert_eq!(p.data(), &[1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 4, 0, 0, 0]);
        p.rewind();
        assert_eq!(Rect::read_from_parcel(&mut p).unwrap(), Rect::new(1, 2, 3, 4));
    }
    #[test]
    fn float_types() {
        let mut p = Parcel::new();
        PointF { x: 1.5, y: -2.0 }.write_to_parcel(&mut p);
        p.rewind();
        assert_eq!(PointF::read_from_parcel(&mut p).unwrap(), PointF { x: 1.5, y: -2.0 });
    }
}
