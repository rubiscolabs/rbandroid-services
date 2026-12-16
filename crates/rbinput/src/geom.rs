//! Geometry used by input dispatch: `Rect`, `Region` (union of rects) and the 2x3 affine
//! `Transform` (`ui::Transform`, libs/ui/Transform.cpp).
//!
//! Convention (verified in `Transform::transform(const vec2&)`):
//!
//! ```text
//! x' = dsdx * x + dtdx * y + tx
//! y' = dtdy * x + dsdy * y + ty
//! ```
//!
//! which is also how `InputConsumer` rebuilds the transform from an `InputMessage`
//! (`transform.set({dsdx, dtdx, tx, dtdy, dsdy, ty, 0, 0, 1})`).

/// Integer rectangle, half open: a point is inside when `left <= x < right && top <= y < bottom`
/// (`Rect` + `Region::contains` in libs/ui; WM frames "[l, r) x [t, b)").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect { left, top, right, bottom }
    }
    /// `Rect::INVALID_RECT` (-1,-1,-1,-1 in the C++).
    pub const INVALID: Rect = Rect { left: -1, top: -1, right: -1, bottom: -1 };
    pub fn is_empty(&self) -> bool {
        self.left >= self.right || self.top >= self.bottom
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
    /// `WindowInfo::overlaps` (libs/gui/WindowInfo.cpp): `!frame.isEmpty() && strict overlap`.
    pub fn overlaps(&self, other: &Rect) -> bool {
        !self.is_empty()
            && self.left < other.right
            && self.right > other.left
            && self.top < other.bottom
            && self.bottom > other.top
    }
    pub fn translate(&self, dx: i32, dy: i32) -> Rect {
        Rect::new(self.left + dx, self.top + dy, self.right + dx, self.bottom + dy)
    }
}

/// A set of rectangles (their union).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Region {
    pub rects: Vec<Rect>,
}

impl Region {
    pub fn new() -> Region {
        Region { rects: Vec::new() }
    }
    pub fn from_rect(r: Rect) -> Region {
        let mut g = Region::new();
        g.add_rect(r);
        g
    }
    pub fn add_rect(&mut self, r: Rect) {
        if !r.is_empty() {
            self.rects.push(r);
        }
    }
    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        self.rects.iter().any(|r| r.contains(x, y))
    }
    pub fn bounds(&self) -> Rect {
        let mut it = self.rects.iter();
        let Some(first) = it.next() else { return Rect::default() };
        let mut b = *first;
        for r in it {
            b.left = b.left.min(r.left);
            b.top = b.top.min(r.top);
            b.right = b.right.max(r.right);
            b.bottom = b.bottom.max(r.bottom);
        }
        b
    }
    pub fn translate(&self, dx: i32, dy: i32) -> Region {
        Region { rects: self.rects.iter().map(|r| r.translate(dx, dy)).collect() }
    }
}

/// 2x3 affine transform, single precision (the wire uses f32).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    pub dsdx: f32,
    pub dtdx: f32,
    pub dtdy: f32,
    pub dsdy: f32,
    pub tx: f32,
    pub ty: f32,
}

impl Default for Transform {
    fn default() -> Self {
        Transform::IDENTITY
    }
}

impl Transform {
    pub const IDENTITY: Transform =
        Transform { dsdx: 1.0, dtdx: 0.0, dtdy: 0.0, dsdy: 1.0, tx: 0.0, ty: 0.0 };

    pub const fn new(dsdx: f32, dtdx: f32, dtdy: f32, dsdy: f32, tx: f32, ty: f32) -> Transform {
        Transform { dsdx, dtdx, dtdy, dsdy, tx, ty }
    }
    pub const fn translate(tx: f32, ty: f32) -> Transform {
        Transform { dsdx: 1.0, dtdx: 0.0, dtdy: 0.0, dsdy: 1.0, tx, ty }
    }
    pub const fn scale(sx: f32, sy: f32) -> Transform {
        Transform { dsdx: sx, dtdx: 0.0, dtdy: 0.0, dsdy: sy, tx: 0.0, ty: 0.0 }
    }
    /// Map a window's display-space frame to window space: what WM puts in `WindowInfo::transform`
    /// for a window at `(left, top)` with uniform scale `s` (window pixels per display pixel).
    /// A touch at display `(x, y)` becomes `((x - left) * s, (y - top) * s)`.
    pub fn for_window(left: f32, top: f32, s: f32) -> Transform {
        Transform { dsdx: s, dtdx: 0.0, dtdy: 0.0, dsdy: s, tx: -left * s, ty: -top * s }
    }
    pub fn is_identity(&self) -> bool {
        *self == Transform::IDENTITY
    }

    pub fn apply(&self, x: f32, y: f32) -> (f32, f32) {
        (self.dsdx * x + self.dtdx * y + self.tx, self.dtdy * x + self.dsdy * y + self.ty)
    }
    /// `transformWithoutTranslation` (Input.cpp): apply the 2x2 part only.
    pub fn apply_vector(&self, x: f32, y: f32) -> (f32, f32) {
        (self.dsdx * x + self.dtdx * y, self.dtdy * x + self.dsdy * y)
    }
    pub fn det(&self) -> f32 {
        self.dsdx * self.dsdy - self.dtdy * self.dtdx
    }
    /// `Transform::inverse`. A singular transform inverts to identity (the C++ would produce
    /// inf/NaN; windows never carry singular transforms and identity is the safe choice).
    pub fn inverse(&self) -> Transform {
        let det = self.det();
        if det == 0.0 || !det.is_finite() {
            return Transform::IDENTITY;
        }
        let idet = 1.0 / det;
        let dsdx = self.dsdy * idet;
        let dtdx = -self.dtdx * idet;
        let dtdy = -self.dtdy * idet;
        let dsdy = self.dsdx * idet;
        let tx = -(dsdx * self.tx + dtdx * self.ty);
        let ty = -(dtdy * self.tx + dsdy * self.ty);
        Transform { dsdx, dtdx, dtdy, dsdy, tx, ty }
    }
    /// `self * rhs`: apply `rhs` first, then `self` (C++ `operator*`).
    pub fn mul(&self, rhs: &Transform) -> Transform {
        Transform {
            dsdx: self.dsdx * rhs.dsdx + self.dtdx * rhs.dtdy,
            dtdx: self.dsdx * rhs.dtdx + self.dtdx * rhs.dsdy,
            dtdy: self.dtdy * rhs.dsdx + self.dsdy * rhs.dtdy,
            dsdy: self.dtdy * rhs.dtdx + self.dsdy * rhs.dsdy,
            tx: self.dsdx * rhs.tx + self.dtdx * rhs.ty + self.tx,
            ty: self.dtdy * rhs.tx + self.dsdy * rhs.ty + self.ty,
        }
    }
    /// Transform a rect (bounding box of the four mapped corners, rounded to the nearest integer).
    /// Exact for the axis-aligned transforms Android uses (scale, translate, 90-degree rotations).
    pub fn apply_rect(&self, r: &Rect) -> Rect {
        let pts = [
            self.apply(r.left as f32, r.top as f32),
            self.apply(r.right as f32, r.top as f32),
            self.apply(r.left as f32, r.bottom as f32),
            self.apply(r.right as f32, r.bottom as f32),
        ];
        let minx = pts.iter().map(|p| p.0).fold(f32::INFINITY, f32::min);
        let maxx = pts.iter().map(|p| p.0).fold(f32::NEG_INFINITY, f32::max);
        let miny = pts.iter().map(|p| p.1).fold(f32::INFINITY, f32::min);
        let maxy = pts.iter().map(|p| p.1).fold(f32::NEG_INFINITY, f32::max);
        Rect::new(minx.round() as i32, miny.round() as i32, maxx.round() as i32, maxy.round() as i32)
    }
    pub fn apply_region(&self, g: &Region) -> Region {
        Region { rects: g.rects.iter().map(|r| self.apply_rect(r)).collect() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_half_open() {
        let r = Rect::new(10, 20, 30, 40);
        assert!(r.contains(10, 20));
        assert!(r.contains(29, 39));
        assert!(!r.contains(30, 20));
        assert!(!r.contains(10, 40));
        assert!(!Rect::new(5, 5, 5, 9).contains(5, 6));
    }

    #[test]
    fn transform_roundtrip() {
        let t = Transform::new(2.0, 0.0, 0.0, 3.0, 5.0, -7.0);
        let (x, y) = t.apply(4.0, 6.0);
        assert_eq!((x, y), (13.0, 11.0));
        let (bx, by) = t.inverse().apply(x, y);
        assert!((bx - 4.0).abs() < 1e-5 && (by - 6.0).abs() < 1e-5);
    }

    #[test]
    fn rot90_rect() {
        // x' = y, y' = 100 - x (a 90 degree rotation of a 100 wide display)
        let t = Transform::new(0.0, 1.0, -1.0, 0.0, 0.0, 100.0);
        let r = t.apply_rect(&Rect::new(10, 20, 30, 50));
        assert_eq!(r, Rect::new(20, 70, 50, 90));
        assert!(r.contains(20, 70) && !r.contains(50, 70));
    }

    #[test]
    fn mul_applies_rhs_first() {
        let a = Transform::translate(10.0, 0.0);
        let b = Transform::scale(2.0, 2.0);
        // (a * b)(p) = a(b(p))
        assert_eq!(a.mul(&b).apply(1.0, 1.0), (12.0, 2.0));
        assert_eq!(b.mul(&a).apply(1.0, 1.0), (22.0, 2.0));
    }

    #[test]
    fn for_window_offsets() {
        let t = Transform::for_window(100.0, 50.0, 1.0);
        assert_eq!(t.apply(110.0, 60.0), (10.0, 10.0));
        let t2 = Transform::for_window(100.0, 50.0, 2.0);
        assert_eq!(t2.apply(110.0, 60.0), (20.0, 20.0));
    }
}
