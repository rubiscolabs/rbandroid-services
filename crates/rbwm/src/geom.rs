//! Plain geometry types mirroring `android.graphics.Rect/Insets/Point` and `android.view.Gravity`.

use std::fmt;

/// `android.graphics.Rect` (left/top/right/bottom, right/bottom exclusive).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl fmt::Debug for Rect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{},{}][{},{}]", self.left, self.top, self.right, self.bottom)
    }
}

impl Rect {
    pub const EMPTY: Rect = Rect { left: 0, top: 0, right: 0, bottom: 0 };

    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect { left, top, right, bottom }
    }
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
    /// `Rect.isEmpty()`: `left >= right || top >= bottom`.
    pub fn is_empty(&self) -> bool {
        self.left >= self.right || self.top >= self.bottom
    }
    pub fn set(&mut self, other: &Rect) {
        *self = *other;
    }
    /// `Rect.contains(Rect)`: non-empty `self` containing `r`.
    pub fn contains_rect(&self, r: &Rect) -> bool {
        self.left < self.right
            && self.top < self.bottom
            && self.left <= r.left
            && self.top <= r.top
            && self.right >= r.right
            && self.bottom >= r.bottom
    }
    pub fn contains_point(&self, x: i32, y: i32) -> bool {
        self.left < self.right && self.top < self.bottom && x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
    /// `Rect.intersect(Rect)`: on overlap, narrows `self` and returns true; otherwise leaves it.
    pub fn intersect(&mut self, o: &Rect) -> bool {
        if self.left < o.right && o.left < self.right && self.top < o.bottom && o.top < self.bottom {
            self.left = self.left.max(o.left);
            self.top = self.top.max(o.top);
            self.right = self.right.min(o.right);
            self.bottom = self.bottom.min(o.bottom);
            true
        } else {
            false
        }
    }
    /// `Rect.setIntersect(a, b)`.
    pub fn set_intersect(&mut self, a: &Rect, b: &Rect) -> bool {
        if a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom {
            self.left = a.left.max(b.left);
            self.top = a.top.max(b.top);
            self.right = a.right.min(b.right);
            self.bottom = a.bottom.min(b.bottom);
            true
        } else {
            false
        }
    }
    /// Intersection or `None`.
    pub fn intersection(&self, o: &Rect) -> Option<Rect> {
        let mut r = Rect::EMPTY;
        if r.set_intersect(self, o) { Some(r) } else { None }
    }
    /// `Rect.union(Rect)`: ignores empty operands like AOSP.
    pub fn union(&mut self, o: &Rect) {
        if o.left < o.right && o.top < o.bottom {
            if self.left < self.right && self.top < self.bottom {
                self.left = self.left.min(o.left);
                self.top = self.top.min(o.top);
                self.right = self.right.max(o.right);
                self.bottom = self.bottom.max(o.bottom);
            } else {
                *self = *o;
            }
        }
    }
    pub fn offset(&mut self, dx: i32, dy: i32) {
        self.left += dx;
        self.right += dx;
        self.top += dy;
        self.bottom += dy;
    }
    pub fn offset_to(&mut self, x: i32, y: i32) {
        self.right += x - self.left;
        self.bottom += y - self.top;
        self.left = x;
        self.top = y;
    }
    /// `Rect.inset(Insets)`.
    pub fn inset(&mut self, i: Insets) {
        self.left += i.left;
        self.top += i.top;
        self.right -= i.right;
        self.bottom -= i.bottom;
    }
    pub fn inset_by(&mut self, l: i32, t: i32, r: i32, b: i32) {
        self.inset(Insets::of(l, t, r, b));
    }
    /// `Rect.scale(float)`.
    pub fn scale(&mut self, s: f32) {
        if s != 1.0 {
            self.left = (self.left as f32 * s + 0.5) as i32;
            self.top = (self.top as f32 * s + 0.5) as i32;
            self.right = (self.right as f32 * s + 0.5) as i32;
            self.bottom = (self.bottom as f32 * s + 0.5) as i32;
        }
    }
}

/// `android.graphics.Insets`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Insets {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl fmt::Debug for Insets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Insets{{{},{},{},{}}}", self.left, self.top, self.right, self.bottom)
    }
}

impl Insets {
    pub const NONE: Insets = Insets { left: 0, top: 0, right: 0, bottom: 0 };
    pub const fn of(left: i32, top: i32, right: i32, bottom: i32) -> Insets {
        Insets { left, top, right, bottom }
    }
    /// `Insets.max`.
    pub fn max(a: Insets, b: Insets) -> Insets {
        Insets::of(a.left.max(b.left), a.top.max(b.top), a.right.max(b.right), a.bottom.max(b.bottom))
    }
    pub fn is_none(&self) -> bool {
        *self == Insets::NONE
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

/// `android.view.Gravity` (absolute, LTR only).
pub mod gravity {
    use super::Rect;

    pub const NO_GRAVITY: i32 = 0;
    pub const AXIS_SPECIFIED: i32 = 1;
    pub const AXIS_PULL_BEFORE: i32 = 2;
    pub const AXIS_PULL_AFTER: i32 = 4;
    pub const AXIS_CLIP: i32 = 8;
    pub const AXIS_X_SHIFT: i32 = 0;
    pub const AXIS_Y_SHIFT: i32 = 4;
    pub const TOP: i32 = (AXIS_PULL_BEFORE | AXIS_SPECIFIED) << AXIS_Y_SHIFT;
    pub const BOTTOM: i32 = (AXIS_PULL_AFTER | AXIS_SPECIFIED) << AXIS_Y_SHIFT;
    pub const LEFT: i32 = (AXIS_PULL_BEFORE | AXIS_SPECIFIED) << AXIS_X_SHIFT;
    pub const RIGHT: i32 = (AXIS_PULL_AFTER | AXIS_SPECIFIED) << AXIS_X_SHIFT;
    pub const CENTER_VERTICAL: i32 = AXIS_SPECIFIED << AXIS_Y_SHIFT;
    pub const CENTER_HORIZONTAL: i32 = AXIS_SPECIFIED << AXIS_X_SHIFT;
    pub const CENTER: i32 = CENTER_VERTICAL | CENTER_HORIZONTAL;
    pub const FILL_VERTICAL: i32 = TOP | BOTTOM;
    pub const FILL_HORIZONTAL: i32 = LEFT | RIGHT;
    pub const FILL: i32 = FILL_VERTICAL | FILL_HORIZONTAL;
    pub const RELATIVE_LAYOUT_DIRECTION: i32 = 0x0080_0000;
    pub const START: i32 = RELATIVE_LAYOUT_DIRECTION | LEFT;
    pub const END: i32 = RELATIVE_LAYOUT_DIRECTION | RIGHT;
    pub const DISPLAY_CLIP_VERTICAL: i32 = 0x1000_0000;
    pub const DISPLAY_CLIP_HORIZONTAL: i32 = 0x0100_0000;

    /// `Gravity.apply(gravity, w, h, container, xAdj, yAdj, outRect)`.
    pub fn apply(g: i32, w: i32, h: i32, c: &Rect, x_adj: i32, y_adj: i32, out: &mut Rect) {
        let xs = (AXIS_PULL_BEFORE | AXIS_PULL_AFTER) << AXIS_X_SHIFT;
        let clip_x = (AXIS_CLIP << AXIS_X_SHIFT) == (g & (AXIS_CLIP << AXIS_X_SHIFT));
        match g & xs {
            0 => {
                out.left = c.left + (c.right - c.left - w) / 2 + x_adj;
                out.right = out.left + w;
                if clip_x {
                    if out.left < c.left {
                        out.left = c.left;
                    }
                    if out.right > c.right {
                        out.right = c.right;
                    }
                }
            }
            x if x == AXIS_PULL_BEFORE << AXIS_X_SHIFT => {
                out.left = c.left + x_adj;
                out.right = out.left + w;
                if clip_x && out.right > c.right {
                    out.right = c.right;
                }
            }
            x if x == AXIS_PULL_AFTER << AXIS_X_SHIFT => {
                out.right = c.right - x_adj;
                out.left = out.right - w;
                if clip_x && out.left < c.left {
                    out.left = c.left;
                }
            }
            _ => {
                out.left = c.left + x_adj;
                out.right = c.right + x_adj;
            }
        }
        let ys = (AXIS_PULL_BEFORE | AXIS_PULL_AFTER) << AXIS_Y_SHIFT;
        let clip_y = (AXIS_CLIP << AXIS_Y_SHIFT) == (g & (AXIS_CLIP << AXIS_Y_SHIFT));
        match g & ys {
            0 => {
                out.top = c.top + (c.bottom - c.top - h) / 2 + y_adj;
                out.bottom = out.top + h;
                if clip_y {
                    if out.top < c.top {
                        out.top = c.top;
                    }
                    if out.bottom > c.bottom {
                        out.bottom = c.bottom;
                    }
                }
            }
            y if y == AXIS_PULL_BEFORE << AXIS_Y_SHIFT => {
                out.top = c.top + y_adj;
                out.bottom = out.top + h;
                if clip_y && out.bottom > c.bottom {
                    out.bottom = c.bottom;
                }
            }
            y if y == AXIS_PULL_AFTER << AXIS_Y_SHIFT => {
                out.bottom = c.bottom - y_adj;
                out.top = out.bottom - h;
                if clip_y && out.top < c.top {
                    out.top = c.top;
                }
            }
            _ => {
                out.top = c.top + y_adj;
                out.bottom = c.bottom + y_adj;
            }
        }
    }

    /// `Gravity.applyDisplay(gravity, display, inoutObj)`.
    pub fn apply_display(g: i32, d: &Rect, o: &mut Rect) {
        if g & DISPLAY_CLIP_VERTICAL != 0 {
            if o.top < d.top {
                o.top = d.top;
            }
            if o.bottom > d.bottom {
                o.bottom = d.bottom;
            }
        } else {
            let mut off = 0;
            if o.top < d.top {
                off = d.top - o.top;
            } else if o.bottom > d.bottom {
                off = d.bottom - o.bottom;
            }
            if off != 0 {
                if o.height() > d.bottom - d.top {
                    o.top = d.top;
                    o.bottom = d.bottom;
                } else {
                    o.top += off;
                    o.bottom += off;
                }
            }
        }
        if g & DISPLAY_CLIP_HORIZONTAL != 0 {
            if o.left < d.left {
                o.left = d.left;
            }
            if o.right > d.right {
                o.right = d.right;
            }
        } else {
            let mut off = 0;
            if o.left < d.left {
                off = d.left - o.left;
            } else if o.right > d.right {
                off = d.right - o.right;
            }
            if off != 0 {
                if o.width() > d.right - d.left {
                    o.left = d.left;
                    o.right = d.right;
                } else {
                    o.left += off;
                    o.right += off;
                }
            }
        }
    }
}
