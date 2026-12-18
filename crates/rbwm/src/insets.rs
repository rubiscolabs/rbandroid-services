//! `InsetsSource`, `InsetsState`, `DisplayCutout`, `RoundedCorners`, `InsetsSourceControl`:
//! the data the app-side `ViewRootImpl`/`InsetsController` consumes, plus the pure calculation
//! helpers it (and the layout code) share. Ported from `android.view.Insets*`.

use std::collections::BTreeMap;

use crate::consts::*;
use crate::geom::{Insets, Point, Rect};

// ---------------------------------------------------------------------------------------------
// ids

/// `InsetsSource.createId(owner, index, type)`. Rubisco has no owner objects: the owner hash is 0.
pub fn create_id(index: i32, type_: u32) -> i32 {
    assert!((0..2048).contains(&index));
    (index << 5) + itype::index_of(type_)
}

/// `InsetsSource.ID_IME`.
pub const ID_IME: i32 = 3; // createId(null, 0, ime())
/// `InsetsSource.ID_IME_CAPTION_BAR` (`createId(null, 1, captionBar())`).
pub const ID_IME_CAPTION_BAR: i32 = (1 << 5) + 2;

/// Ids Rubisco assigns to shell-provided sources (index 0 of each type, owner-less).
pub mod ids {
    pub const STATUS_BAR: i32 = (0 << 5) + 0;
    pub const NAVIGATION_BAR: i32 = (0 << 5) + 1;
    pub const CAPTION_BAR: i32 = (0 << 5) + 2;
    pub const SYSTEM_GESTURES: i32 = (0 << 5) + 4;
    pub const MANDATORY_GESTURES: i32 = (0 << 5) + 5;
    pub const TAPPABLE_STATUS: i32 = (0 << 5) + 6;
    /// `DisplayFrames.ID_DISPLAY_CUTOUT_*` (`createId(null, n, displayCutout())`).
    pub const CUTOUT_LEFT: i32 = (0 << 5) + 7;
    pub const CUTOUT_TOP: i32 = (1 << 5) + 7;
    pub const CUTOUT_RIGHT: i32 = (2 << 5) + 7;
    pub const CUTOUT_BOTTOM: i32 = (3 << 5) + 7;
    /// Tappable element of the navigation bar (index 1 so it differs from the status one).
    pub const TAPPABLE_NAV: i32 = (1 << 5) + 6;
    /// The back-gesture strips along the display's left and right edges (`NavigationBar`'s `InsetsFrameProvider`s
    /// of type `systemGestures` with an `insetsSize` on one side; index 1 and 2, index 0 is the bottom one).
    pub const GESTURE_LEFT: i32 = (1 << 5) + 4;
    pub const GESTURE_RIGHT: i32 = (2 << 5) + 4;
}

// ---------------------------------------------------------------------------------------------
// InsetsSource

/// `InsetsSource.FLAG_*`.
pub mod sflag {
    pub const SUPPRESS_SCRIM: u32 = 1;
    pub const INSETS_ROUNDED_CORNER: u32 = 1 << 1;
    pub const FORCE_CONSUMING: u32 = 1 << 2;
    pub const ANIMATE_RESIZING: u32 = 1 << 3;
    pub const FORCE_CONSUMING_OPAQUE_CAPTION_BAR: u32 = 1 << 4;
    pub const INVALID: u32 = 1 << 5;
}

/// `InsetsSource.SIDE_*`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SideHint {
    #[default]
    None,
    Left,
    Top,
    Right,
    Bottom,
    Unknown,
}

impl SideHint {
    /// `InsetsSource.getInsetSide`.
    pub fn of(i: Insets) -> SideHint {
        if i.is_none() {
            SideHint::None
        } else if i.left != 0 {
            SideHint::Left
        } else if i.top != 0 {
            SideHint::Top
        } else if i.right != 0 {
            SideHint::Right
        } else if i.bottom != 0 {
            SideHint::Bottom
        } else {
            SideHint::Unknown
        }
    }
}

/// `android.view.InsetsSource`.
#[derive(Clone, Debug, PartialEq)]
pub struct InsetsSource {
    pub id: i32,
    /// A single `itype::*` bit.
    pub type_: u32,
    pub frame: Rect,
    pub visible_frame: Option<Rect>,
    pub visible: bool,
    pub flags: u32,
    pub side_hint: SideHint,
    pub bounding_rects: Option<Vec<Rect>>,
    pub attached_insets: Option<Insets>,
}

impl InsetsSource {
    /// `new InsetsSource(id, type)`: visible iff the type is default-visible.
    pub fn new(id: i32, type_: u32) -> InsetsSource {
        InsetsSource {
            id,
            type_,
            frame: Rect::EMPTY,
            visible_frame: None,
            visible: (itype::DEFAULT_VISIBLE & type_) != 0,
            flags: 0,
            side_hint: SideHint::None,
            bounding_rects: None,
            attached_insets: None,
        }
    }

    pub fn with_frame(mut self, f: Rect) -> Self {
        self.frame = f;
        self
    }
    pub fn with_visible(mut self, v: bool) -> Self {
        self.visible = v;
        self
    }
    pub fn has_flags(&self, f: u32) -> bool {
        self.flags & f == f
    }

    /// `InsetsSource.updateSideHint(bounds)`.
    pub fn update_side_hint(&mut self, bounds: &Rect) {
        let i = match self.attached_insets {
            Some(a) => a,
            None => self.calculate_arbitrary_insets(bounds, &self.frame.clone(), true),
        };
        self.side_hint = SideHint::of(i);
    }

    /// `InsetsSource.calculateInsets`.
    pub fn calculate_insets(&self, relative: &Rect, host_bounds: Option<&Rect>, ignore_visibility: bool) -> Insets {
        if self.attached_insets.is_some() {
            self.calculate_attached_insets(relative, host_bounds, ignore_visibility)
        } else {
            self.calculate_arbitrary_insets(relative, &self.frame, ignore_visibility)
        }
    }

    /// `InsetsSource.calculateVisibleInsets`.
    pub fn calculate_visible_insets(&self, relative: &Rect, host_bounds: Option<&Rect>) -> Insets {
        if self.attached_insets.is_some() {
            self.calculate_attached_insets(relative, host_bounds, false)
        } else {
            let f = self.visible_frame.unwrap_or(self.frame);
            self.calculate_arbitrary_insets(relative, &f, false)
        }
    }

    fn calculate_arbitrary_insets(&self, relative: &Rect, frame: &Rect, ignore_visibility: bool) -> Insets {
        if !ignore_visibility && !self.visible {
            return Insets::NONE;
        }
        if self.type_ == itype::CAPTION_BAR {
            return if self.id == ID_IME_CAPTION_BAR {
                Insets::of(0, 0, 0, frame.height())
            } else {
                Insets::of(0, frame.height(), 0, 0)
            };
        }
        let mut tmp = Rect::EMPTY;
        let has_intersection = if relative.is_empty() {
            get_intersection(frame, relative, &mut tmp)
        } else {
            tmp.set_intersect(frame, relative)
        };
        if !has_intersection {
            return Insets::NONE;
        }
        // IME always intersects at the bottom (InsetsSource.calculateArbitraryInsets TODO).
        if self.type_ == itype::IME {
            return Insets::of(0, 0, 0, tmp.height());
        }
        if tmp == *relative {
            // Covering all sides.
            return match self.side_hint {
                SideHint::Top => Insets::of(0, tmp.height(), 0, 0),
                SideHint::Right => Insets::of(0, 0, tmp.width(), 0),
                SideHint::Bottom => Insets::of(0, 0, 0, tmp.height()),
                _ => Insets::of(tmp.width(), 0, 0, 0),
            };
        } else if tmp.width() == relative.width() {
            // Intersecting at top/bottom.
            if tmp.top == relative.top {
                return Insets::of(0, tmp.height(), 0, 0);
            } else if tmp.bottom == relative.bottom {
                return Insets::of(0, 0, 0, tmp.height());
            }
            // "if this is a top-inset (eg statusbar), always apply it to the top"
            if tmp.top == 0 {
                return Insets::of(0, tmp.height(), 0, 0);
            }
        } else if tmp.height() == relative.height() {
            // Intersecting at left/right.
            if tmp.left == relative.left {
                return Insets::of(tmp.width(), 0, 0, 0);
            } else if tmp.right == relative.right {
                return Insets::of(0, 0, tmp.width(), 0);
            }
        } else {
            // Partial coverage: the side hint decides.
            match self.side_hint {
                SideHint::Left if tmp.left == relative.left => return Insets::of(tmp.width(), 0, 0, 0),
                SideHint::Top if tmp.top == relative.top => return Insets::of(0, tmp.height(), 0, 0),
                SideHint::Right if tmp.right == relative.right => return Insets::of(0, 0, tmp.width(), 0),
                SideHint::Bottom if tmp.bottom == relative.bottom => return Insets::of(0, 0, 0, tmp.height()),
                _ => {}
            }
        }
        Insets::NONE
    }

    fn calculate_attached_insets(&self, relative: &Rect, host_bounds: Option<&Rect>, ignore_visibility: bool) -> Insets {
        let host = host_bounds.expect("a local relative insets requires the host container bounds");
        if !ignore_visibility && !self.visible {
            return Insets::NONE;
        }
        let a = self.attached_insets.unwrap();
        if !a.is_none() {
            let mut h = *host;
            h.inset(a);
            let mut t = Rect::EMPTY;
            return if t.set_intersect(&h, relative) {
                Insets::of(t.left - relative.left, t.top - relative.top, relative.right - t.right, relative.bottom - t.bottom)
            } else {
                Insets::NONE
            };
        }
        Insets::NONE
    }
}

/// `InsetsSource.getIntersection` (touching edges count).
fn get_intersection(a: &Rect, b: &Rect, out: &mut Rect) -> bool {
    if a.left <= b.right && b.left <= a.right && a.top <= b.bottom && b.top <= a.bottom {
        out.left = a.left.max(b.left);
        out.top = a.top.max(b.top);
        out.right = a.right.min(b.right);
        out.bottom = a.bottom.min(b.bottom);
        true
    } else {
        *out = Rect::EMPTY;
        false
    }
}

// ---------------------------------------------------------------------------------------------
// DisplayCutout / RoundedCorners

/// Which display edge a cutout rect belongs to (`DisplayCutout.Bounds` slots).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CutoutSide {
    Left,
    Top,
    Right,
    Bottom,
}

impl CutoutSide {
    /// Side after the display is rotated by `rotation` (counter-clockwise quarter turns).
    fn rotated(self, rotation: i32) -> CutoutSide {
        let order = [CutoutSide::Left, CutoutSide::Bottom, CutoutSide::Right, CutoutSide::Top];
        // ROTATION_90: top->left, left->bottom, bottom->right, right->top.
        let i = order.iter().position(|s| *s == self).unwrap();
        // Walk the *inverse*: Top(3)->Left(0) is +1 mod 4.
        order[(i + rotation.rem_euclid(4) as usize) % 4]
    }
}

/// `android.view.DisplayCutout`: bounding rects (display coordinates) per edge plus safe insets.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct DisplayCutout {
    pub safe_insets: Insets,
    pub waterfall_insets: Insets,
    pub bounds: Vec<(CutoutSide, Rect)>,
}

impl DisplayCutout {
    pub const NO_CUTOUT: DisplayCutout = DisplayCutout { safe_insets: Insets::NONE, waterfall_insets: Insets::NONE, bounds: Vec::new() };

    /// `DisplayCutout.isEmpty()` (`mInner.isEmpty()`): no safe insets and no bounds.
    pub fn is_empty(&self) -> bool {
        self.safe_insets.is_none() && self.waterfall_insets.is_none() && self.bounds.iter().all(|(_, r)| r.is_empty())
    }

    /// Builds a cutout for a `w`x`h` display, deriving the safe insets from the rects like
    /// `DisplayCutout.computeSafeInsets`.
    pub fn from_bounds(w: i32, h: i32, bounds: Vec<(CutoutSide, Rect)>) -> DisplayCutout {
        let mut s = Insets::NONE;
        for (side, r) in &bounds {
            if r.is_empty() {
                continue;
            }
            match side {
                CutoutSide::Top => s.top = s.top.max(r.bottom),
                CutoutSide::Bottom => s.bottom = s.bottom.max(h - r.top),
                CutoutSide::Left => s.left = s.left.max(r.right),
                CutoutSide::Right => s.right = s.right.max(w - r.left),
            }
        }
        DisplayCutout { safe_insets: s, waterfall_insets: Insets::NONE, bounds }
    }

    /// The cutout as seen when the display `w`x`h` (natural size) is rotated by `rotation`
    /// (`DisplayContent.calculateDisplayCutoutForRotation`, `RotationUtils.rotateBounds`).
    pub fn rotated(&self, w: i32, h: i32, rotation: i32) -> DisplayCutout {
        let rotation = rotation.rem_euclid(4);
        if rotation == ROTATION_0 || self.is_empty() {
            return self.clone();
        }
        let bounds: Vec<(CutoutSide, Rect)> = self
            .bounds
            .iter()
            .map(|(s, r)| {
                let mut o = *r;
                rotate_bounds(&mut o, w, h, rotation);
                (s.rotated(rotation), o)
            })
            .collect();
        let (nw, nh) = if rotation == ROTATION_90 || rotation == ROTATION_270 { (h, w) } else { (w, h) };
        let mut c = DisplayCutout::from_bounds(nw, nh, bounds);
        // waterfall insets rotate like the sides.
        let wf = self.waterfall_insets;
        c.waterfall_insets = match rotation {
            ROTATION_90 => Insets::of(wf.top, wf.right, wf.bottom, wf.left),
            ROTATION_180 => Insets::of(wf.right, wf.bottom, wf.left, wf.top),
            _ => Insets::of(wf.bottom, wf.left, wf.top, wf.right),
        };
        c
    }

    /// `DisplayCutout.inset(l, t, r, b)`.
    pub fn inset(&self, l: i32, t: i32, r: i32, b: i32) -> DisplayCutout {
        if (l == 0 && t == 0 && r == 0 && b == 0) || (self.bounds.iter().all(|(_, x)| x.is_empty()) && self.waterfall_insets.is_none()) {
            return self.clone();
        }
        fn inset_insets(l: i32, t: i32, r: i32, b: i32, mut i: Insets) -> Insets {
            if t > 0 || i.top > 0 {
                i.top = (i.top - t).max(0);
            }
            if b > 0 || i.bottom > 0 {
                i.bottom = (i.bottom - b).max(0);
            }
            if l > 0 || i.left > 0 {
                i.left = (i.left - l).max(0);
            }
            if r > 0 || i.right > 0 {
                i.right = (i.right - r).max(0);
            }
            i
        }
        let safe = inset_insets(l, t, r, b, self.safe_insets);
        if l == 0 && t == 0 && safe == self.safe_insets {
            return self.clone();
        }
        let wf = inset_insets(l, t, r, b, self.waterfall_insets);
        let bounds = self
            .bounds
            .iter()
            .map(|(s, rc)| {
                let mut x = *rc;
                if !x.is_empty() {
                    x.offset(-l, -t);
                }
                (*s, x)
            })
            .collect();
        DisplayCutout { safe_insets: safe, waterfall_insets: wf, bounds }
    }

    /// `DisplayCutout.scale`.
    pub fn scale(&mut self, s: f32) {
        let f = |v: i32| (v as f32 * s + 0.5) as i32;
        self.safe_insets = Insets::of(f(self.safe_insets.left), f(self.safe_insets.top), f(self.safe_insets.right), f(self.safe_insets.bottom));
        for (_, r) in &mut self.bounds {
            r.scale(s);
        }
    }
}

/// `RotationUtils.rotateBounds(inOutBounds, parentWidth, parentHeight, rotation)`.
pub fn rotate_bounds(b: &mut Rect, pw: i32, ph: i32, rotation: i32) {
    let (ol, ot) = (b.left, b.top);
    match rotation {
        ROTATION_90 => {
            b.left = b.top;
            b.top = pw - b.right;
            b.right = b.bottom;
            b.bottom = pw - ol;
        }
        ROTATION_180 => {
            b.left = pw - b.right;
            b.right = pw - ol;
            b.top = ph - b.bottom;
            b.bottom = ph - ot;
        }
        ROTATION_270 => {
            b.left = ph - b.bottom;
            b.bottom = b.right;
            b.right = ph - b.top;
            b.top = ol;
        }
        _ => {}
    }
}

/// One `RoundedCorner`: radius and centre in display coordinates (radius 0 = none).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct RoundedCorner {
    pub radius: i32,
    pub cx: i32,
    pub cy: i32,
}

/// `android.view.RoundedCorners`: positions TL, TR, BR, BL.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct RoundedCorners {
    pub corners: [RoundedCorner; 4],
}

impl RoundedCorners {
    pub const NONE: RoundedCorners = RoundedCorners { corners: [RoundedCorner { radius: 0, cx: 0, cy: 0 }; 4] };

    /// Corners for a `w`x`h` display with the given radii (TL, TR, BR, BL).
    pub fn from_radii(w: i32, h: i32, radii: [i32; 4]) -> RoundedCorners {
        let mut c = [RoundedCorner::default(); 4];
        for (i, &r) in radii.iter().enumerate() {
            c[i] = Self::create(i, r, w, h);
        }
        RoundedCorners { corners: c }
    }

    fn create(pos: usize, r: i32, w: i32, h: i32) -> RoundedCorner {
        if r <= 0 {
            return RoundedCorner { radius: r, cx: 0, cy: 0 };
        }
        match pos {
            0 => RoundedCorner { radius: r, cx: r, cy: r },
            1 => RoundedCorner { radius: r, cx: w - r, cy: r },
            2 => RoundedCorner { radius: r, cx: w - r, cy: h - r },
            _ => RoundedCorner { radius: r, cx: r, cy: h - r },
        }
    }

    pub fn is_empty(&self) -> bool {
        self.corners.iter().all(|c| c.radius <= 0)
    }

    /// `RoundedCorners.rotate(rotation, initialW, initialH)`.
    pub fn rotate(&self, rotation: i32, w: i32, h: i32) -> RoundedCorners {
        let rotation = rotation.rem_euclid(4);
        if rotation == ROTATION_0 {
            return *self;
        }
        let flipped = rotation == ROTATION_90 || rotation == ROTATION_270;
        let mut out = [RoundedCorner::default(); 4];
        for i in 0..4usize {
            let np = (i as i32 - rotation + 4) as usize % 4;
            out[np] = Self::create(np, self.corners[i].radius, if flipped { h } else { w }, if flipped { w } else { h });
        }
        RoundedCorners { corners: out }
    }

    /// `RoundedCorners.inset(l, t, r, b)`.
    pub fn inset(&self, l: i32, t: i32, r: i32, b: i32) -> RoundedCorners {
        let mut out = [RoundedCorner::default(); 4];
        for i in 0..4 {
            let c = self.corners[i];
            if c.radius <= 0 {
                out[i] = RoundedCorner::default();
                continue;
            }
            let has = match i {
                0 => c.radius > t && c.radius > l,
                1 => c.radius > t && c.radius > r,
                2 => c.radius > b && c.radius > r,
                _ => c.radius > b && c.radius > l,
            };
            out[i] = RoundedCorner { radius: c.radius, cx: if has { c.cx - l } else { 0 }, cy: if has { c.cy - t } else { 0 } };
        }
        RoundedCorners { corners: out }
    }
}

// ---------------------------------------------------------------------------------------------
// InsetsState

/// `android.view.DisplayShape`: the panel's outline, as the natural-orientation SVG path and the rotation it is shown at.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ShapeInfo {
    /// Path data in natural display pixels (`""` = `DisplayShape.NONE`).
    pub spec: String,
    /// Natural (rotation 0) display size.
    pub width: i32,
    pub height: i32,
    pub rotation: i32,
}

impl ShapeInfo {
    /// `DisplayShape.fromSpecString(spec or default rectangle, 1, w, h).setRotation(rotation)`.
    pub fn for_display(spec: Option<&str>, w: i32, h: i32, rotation: i32) -> ShapeInfo {
        let spec = match spec {
            Some(s) if !s.is_empty() => s.to_string(),
            _ => format!("M0,0 L{w},0 L{w},{h} L0,{h} Z"),
        };
        ShapeInfo { spec, width: w, height: h, rotation: rotation.rem_euclid(4) }
    }
}

/// `android.view.InsetsState`.
#[derive(Clone, Debug, PartialEq)]
pub struct InsetsState {
    pub sources: BTreeMap<i32, InsetsSource>,
    pub display_frame: Rect,
    pub display_cutout: DisplayCutout,
    pub rounded_corners: RoundedCorners,
    pub rounded_corner_frame: Rect,
    /// `InsetsState.setDisplayShape` (`DisplayPolicy`): `None` = `DisplayShape.NONE`.
    pub display_shape: Option<ShapeInfo>,
    pub seq: i32,
}

impl Default for InsetsState {
    fn default() -> Self {
        InsetsState {
            sources: BTreeMap::new(),
            display_frame: Rect::EMPTY,
            display_cutout: DisplayCutout::default(),
            rounded_corners: RoundedCorners::NONE,
            rounded_corner_frame: Rect::EMPTY,
            display_shape: None,
            seq: crate::seq::INIT_SEQ,
        }
    }
}

impl InsetsState {
    pub fn peek_source(&self, id: i32) -> Option<&InsetsSource> {
        self.sources.get(&id)
    }
    pub fn add_source(&mut self, s: InsetsSource) {
        self.sources.insert(s.id, s);
    }
    pub fn remove_source(&mut self, id: i32) {
        self.sources.remove(&id);
    }
    pub fn get_or_create_source(&mut self, id: i32, type_: u32) -> &mut InsetsSource {
        self.sources.entry(id).or_insert_with(|| InsetsSource::new(id, type_))
    }

    /// `InsetsState.getDisplayCutoutSafe`.
    pub fn display_cutout_safe(&self) -> Rect {
        let mut o = Rect::new(MIN_X, MIN_Y, MAX_X, MAX_Y);
        let c = &self.display_cutout;
        let d = &self.display_frame;
        if !c.is_empty() {
            if c.safe_insets.left > 0 {
                o.left = d.left + c.safe_insets.left;
            }
            if c.safe_insets.top > 0 {
                o.top = d.top + c.safe_insets.top;
            }
            if c.safe_insets.right > 0 {
                o.right = d.right - c.safe_insets.right;
            }
            if c.safe_insets.bottom > 0 {
                o.bottom = d.bottom - c.safe_insets.bottom;
            }
        }
        o
    }

    /// `InsetsState.calculateInsets(frame, hostBounds, types, ignoreVisibility)`.
    pub fn calculate_insets(&self, frame: &Rect, host_bounds: Option<&Rect>, types: u32, ignore_visibility: bool) -> Insets {
        let mut insets = Insets::NONE;
        for s in self.sources.values().rev() {
            if s.type_ & types == 0 {
                continue;
            }
            insets = Insets::max(s.calculate_insets(frame, host_bounds, ignore_visibility), insets);
        }
        insets
    }

    /// `InsetsState.calculateInsets(frame, hostBounds, types, requestedVisibleTypes)`: only
    /// types the window requested visible, regardless of source visibility.
    pub fn calculate_insets_requested(&self, frame: &Rect, host_bounds: Option<&Rect>, types: u32, requested_visible: u32) -> Insets {
        let mut insets = Insets::NONE;
        for s in self.sources.values().rev() {
            if s.type_ & types & requested_visible == 0 {
                continue;
            }
            insets = Insets::max(s.calculate_insets(frame, host_bounds, true), insets);
        }
        insets
    }

    /// `InsetsState.set(other, types)`: copy display info and only the sources of `types`.
    pub fn set_types(&mut self, other: &InsetsState, types: u32) {
        self.display_frame = other.display_frame;
        self.display_cutout = other.display_cutout.clone();
        self.rounded_corners = other.rounded_corners;
        self.rounded_corner_frame = other.rounded_corner_frame;
        self.seq = other.seq;
        if types == 0 {
            return;
        }
        self.sources.retain(|_, s| s.type_ & types == 0);
        for s in other.sources.values() {
            if s.type_ & types != 0 {
                self.sources.insert(s.id, s.clone());
            }
        }
    }

    /// `InsetsState.scale`.
    pub fn scale(&mut self, s: f32) {
        self.display_frame.scale(s);
        self.display_cutout.scale(s);
        self.rounded_corner_frame.scale(s);
        for src in self.sources.values_mut() {
            src.frame.scale(s);
            if let Some(v) = src.visible_frame.as_mut() {
                v.scale(s);
            }
        }
    }

    /// `InsetsState.calculateUncontrollableInsetsFromFrame`.
    pub fn calculate_uncontrollable_insets_from_frame(&self, frame: &Rect, host_bounds: Option<&Rect>) -> u32 {
        let mut blocked = 0;
        for s in self.sources.values() {
            let i = s.calculate_insets(frame, host_bounds, true);
            let (w, h) = (s.frame.width(), s.frame.height());
            if !(i.left == w || i.right == w || i.top == h || i.bottom == h) {
                blocked |= s.type_;
            }
        }
        blocked
    }

    /// `InsetsState.equals(o, excludesCaptionBar, excludesInvisibleIme, excludesInvalidSource)`.
    pub fn equals_with(&self, o: &InsetsState, excl_caption: bool, excl_invisible_ime: bool, excl_invalid: bool) -> bool {
        if self.display_frame != o.display_frame
            || self.display_cutout != o.display_cutout
            || self.rounded_corners != o.rounded_corners
            || self.rounded_corner_frame != o.rounded_corner_frame
        {
            return false;
        }
        let keep = |s: &&InsetsSource| {
            !((excl_caption && s.type_ == itype::CAPTION_BAR)
                || (excl_invisible_ime && s.type_ == itype::IME && !s.visible)
                || (excl_invalid && s.has_flags(sflag::INVALID)))
        };
        let a: Vec<&InsetsSource> = self.sources.values().filter(keep).collect();
        let b: Vec<&InsetsSource> = o.sources.values().filter(keep).collect();
        a == b
    }

    /// The insets an app would compute for `frame` from the sources of `types`
    /// (`WindowInsets.getInsets(types)` modulo consumption): per-type max of visible sources.
    pub fn insets_for(&self, frame: &Rect, types: u32) -> Insets {
        self.calculate_insets(frame, Some(frame), types, false)
    }
}

// ---------------------------------------------------------------------------------------------
// controls

/// Opaque handle to a surface "leash" the Host created for an insets source
/// (`InsetsSourceControl.getLeash()`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct LeashId(pub u64);

/// `android.view.InsetsSourceControl`.
#[derive(Clone, Debug, PartialEq)]
pub struct InsetsControl {
    pub id: i32,
    pub type_: u32,
    /// `None` is a "fake" control: the client may request visibility but cannot move a surface.
    pub leash: Option<LeashId>,
    pub initially_visible: bool,
    pub surface_position: Point,
    pub insets_hint: Insets,
}
